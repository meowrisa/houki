//! The tray icon over D-Bus: a `org.kde.StatusNotifierItem` with a `com.canonical.dbusmenu`
//! menu. It counts as available only while a watcher with a host is there to draw it, so a
//! window is never hidden with nowhere to come back from. GNOME has none without an extension.
//!
//! Everything runs on one thread that sleeps on the bus; dropping the backend ends it, and
//! closing its connection takes the icon away.

use crate::shell::tray::{TrayBackend, TrayCommand};
use futures_lite::{StreamExt as _, future};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use zbus::{
    MatchRule, MessageStream,
    message::Type,
    zvariant::{ObjectPath, OwnedValue, Structure, Value},
};

const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// A panel that restarts is given this long before its absence is acted on.
const GRACE: Duration = Duration::from_secs(3);

/// The menu, by item id.
const MENU: [(i32, &str, TrayCommand); 3] = [
    (1, "Show Houki", TrayCommand::ShowWindow),
    (
        2,
        "Stop voice and sharing",
        TrayCommand::StopVoiceAndSharing,
    ),
    (3, "Exit Houki", TrayCommand::Exit),
];

type Events = mpsc::UnboundedSender<TrayCommand>;
type Pixmap = (i32, i32, Vec<u8>);
type Properties = HashMap<String, OwnedValue>;
type Layout = (i32, Properties, Vec<OwnedValue>);

/// Starts the icon. `None` without a session bus; whether anything draws it arrives later
/// as [`TrayCommand::Availability`].
pub fn backend(events: Events) -> Option<Box<dyn TrayBackend>> {
    if !super::has_session_bus() {
        return None;
    }
    let available = Arc::new(AtomicBool::new(false));
    let (stop, stopped) = oneshot::channel::<()>();
    let shared = available.clone();
    std::thread::Builder::new()
        .name("houki-tray".into())
        .spawn(move || {
            // A new name each time: an icon just turned off may not have let go yet.
            static ICONS: AtomicU32 = AtomicU32::new(1);
            let number = ICONS.fetch_add(1, Ordering::Relaxed);
            let name = format!("{ITEM}-{}-{number}", std::process::id());
            if zbus::block_on(run(&name, &events, &shared, stopped)).is_err() {
                shared.store(false, Ordering::Release);
                let _ = events.send(TrayCommand::Availability(false));
            }
        })
        .ok()?;
    Some(Box::new(Tray {
        available,
        _stop: stop,
    }))
}

struct Tray {
    available: Arc<AtomicBool>,
    _stop: oneshot::Sender<()>,
}

impl TrayBackend for Tray {
    fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    /// Notifications do not go through the tray here.
    fn show_balloon(&mut self, _: &str, _: &str) -> bool {
        false
    }

    fn set_theme(&mut self, _: u32, _: u32, _: u32, _: u32) {}

    fn poll_command(&mut self) -> Option<TrayCommand> {
        None
    }
}

enum Next {
    Signal(Option<zbus::Result<zbus::Message>>),
    GraceOver,
    Stop,
}

async fn run(
    name: &str,
    events: &Events,
    available: &AtomicBool,
    mut stopped: oneshot::Receiver<()>,
) -> zbus::Result<()> {
    let item = Item {
        events: events.clone(),
        icons: icons(),
    };
    let conn = zbus::connection::Builder::session()?
        .method_timeout(super::BUS_TIMEOUT)
        .serve_at(ITEM_PATH, item)?
        .serve_at(
            MENU_PATH,
            Menu {
                events: events.clone(),
            },
        )?
        .build()
        .await?;
    conn.request_name(name).await?;

    // Subscribed before the first look, so a watcher appearing meanwhile is not missed.
    let owner = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, WATCHER)?
        .build();
    let hosts = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(WATCHER)?
        .build();
    let mut signals = MessageStream::for_match_rule(owner, &conn, Some(16))
        .await?
        .or(MessageStream::for_match_rule(hosts, &conn, Some(16)).await?);

    let mut reported = None;
    let mut lost = false;
    let mut present = register(&conn, name).await;
    loop {
        available.store(present, Ordering::Release);
        if present || reported.is_none() {
            lost = false;
            if reported != Some(present) {
                reported = Some(present);
                let _ = events.send(TrayCommand::Availability(present));
            }
        } else if reported == Some(true) {
            lost = true;
        }
        let next = future::or(
            async {
                let _ = (&mut stopped).await;
                Next::Stop
            },
            future::or(async { Next::Signal(signals.next().await) }, async {
                if lost {
                    async_io::Timer::after(GRACE).await;
                } else {
                    future::pending::<()>().await;
                }
                Next::GraceOver
            }),
        )
        .await;
        match next {
            Next::Stop => return Ok(()),
            Next::GraceOver => {
                lost = false;
                reported = Some(false);
                let _ = events.send(TrayCommand::Availability(false));
            }
            Next::Signal(None) => return Err(zbus::Error::Failure("the bus is gone".into())),
            Next::Signal(Some(signal)) => {
                let signal = signal?;
                let header = signal.header();
                match header.member().map(|member| member.as_str()) {
                    Some("NameOwnerChanged") => {
                        let (_, _, new): (String, String, String) = signal.body().deserialize()?;
                        present = !new.is_empty() && register(&conn, name).await;
                    }
                    Some("StatusNotifierHostRegistered" | "StatusNotifierHostUnregistered") => {
                        present = register(&conn, name).await;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Registers the item and says whether some host will show it.
async fn register(conn: &zbus::Connection, name: &str) -> bool {
    let registered = conn
        .call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some(WATCHER),
            "RegisterStatusNotifierItem",
            &(name,),
        )
        .await;
    if registered.is_err() {
        return false;
    }
    let host = conn
        .call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, "IsStatusNotifierHostRegistered"),
        )
        .await;
    host.ok()
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false)
}

/// The icon at the usual tray sizes, as ARGB in network byte order.
fn icons() -> Vec<Pixmap> {
    super::app_icons(&[16, 22, 24, 32, 48, 64])
        .into_iter()
        .map(|art| {
            let edge = art.width() as i32;
            let argb = art
                .pixels()
                .flat_map(|pixel| {
                    let [red, green, blue, alpha] = pixel.0;
                    [alpha, red, green, blue]
                })
                .collect();
            (edge, edge, argb)
        })
        .collect()
}

struct Item {
    events: Events,
    icons: Vec<Pixmap>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "Communications"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "houki"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "Houki"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.icons.clone()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        (String::new(), Vec::new(), "Houki".into(), String::new())
    }

    /// False: a left click activates, and only a right click opens the menu.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.events.send(TrayCommand::ShowWindow);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        let _ = self.events.send(TrayCommand::ShowWindow);
    }

    /// Hosts that read `Menu` draw it themselves.
    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    /// Plasma sends this before a click, so that a Wayland window may take the focus.
    fn provide_xdg_activation_token(&self, token: String) {
        super::window::offer_token(token);
    }
}

struct Menu {
    events: Events,
}

fn properties(id: i32) -> Option<Properties> {
    let (key, value) = if id == 0 {
        ("children-display", "submenu")
    } else {
        ("label", MENU.iter().find(|item| item.0 == id)?.1)
    };
    let value = Value::from(value).try_to_owned().ok()?;
    Some(HashMap::from([(key.to_string(), value)]))
}

fn layout(parent: i32, depth: i32) -> Option<Layout> {
    let children = if parent == 0 && depth != 0 {
        MENU.iter()
            .filter_map(|&(id, ..)| {
                let child = (id, properties(id)?, Vec::<OwnedValue>::new());
                Value::from(Structure::from(child)).try_to_owned().ok()
            })
            .collect()
    } else {
        Vec::new()
    };
    Some((parent, properties(parent)?, children))
}

impl Menu {
    fn clicked(&self, id: i32, event: &str) -> bool {
        let Some(&(_, _, command)) = MENU.iter().find(|item| item.0 == id) else {
            return false;
        };
        if event == "clicked" {
            let _ = self.events.send(command);
        }
        true
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        layout(parent_id, recursion_depth)
            .map(|layout| (1, layout))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such item".into()))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        let ids = if ids.is_empty() {
            std::iter::once(0)
                .chain(MENU.iter().map(|item| item.0))
                .collect()
        } else {
            ids
        };
        ids.into_iter()
            .filter_map(|id| Some((id, properties(id)?)))
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
        properties(id)
            .and_then(|mut all| all.remove(name))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no such property".into()))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        self.clicked(id, event_id);
    }

    /// Returns the ids that do not exist.
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        events
            .into_iter()
            .filter_map(|(id, event, ..)| (!self.clicked(id, &event)).then_some(id))
            .collect()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_lists_the_three_commands() {
        let (id, properties, children) = layout(0, -1).expect("the root");
        assert_eq!(id, 0);
        assert!(properties.contains_key("children-display"));
        let labels: Vec<String> = children
            .into_iter()
            .map(|child| {
                let (_, mut properties, _): Layout = child.try_into().expect("a layout");
                properties
                    .remove("label")
                    .and_then(|label| label.try_into().ok())
                    .expect("a label")
            })
            .collect();
        assert_eq!(
            labels,
            ["Show Houki", "Stop voice and sharing", "Exit Houki"]
        );
        assert!(layout(9, -1).is_none());
    }

    #[test]
    fn only_a_click_runs_a_command() {
        let (events, mut sent) = mpsc::unbounded_channel();
        let menu = Menu { events };
        assert!(menu.clicked(2, "hovered"));
        assert!(!menu.clicked(9, "clicked"));
        assert!(sent.try_recv().is_err());
        assert!(menu.clicked(3, "clicked"));
        assert_eq!(sent.try_recv(), Ok(TrayCommand::Exit));
    }

    #[test]
    fn icons_are_square_argb() {
        let icons = icons();
        assert_eq!(icons.len(), 6);
        for (width, height, bytes) in icons {
            assert_eq!(width, height);
            assert_eq!(bytes.len(), (width * height * 4) as usize);
        }
    }
}
