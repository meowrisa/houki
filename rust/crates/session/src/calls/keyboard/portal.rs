//! Background voice shortcuts on Wayland: `org.freedesktop.portal.GlobalShortcuts`.
//! One thread, started only when asked for, sleeps on the bus between signals.

use aaacord_state::shortcuts::{Action, Chord, Mods};
use ashpd::desktop::global_shortcuts::{
    BindShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut,
};
use ashpd::zbus;
use futures_lite::future;
use futures_util::StreamExt as _;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Background {
    /// Not asked for, or not needed here.
    Off,
    /// Waiting on the desktop, which may be asking the user.
    Binding,
    /// Bound. The text names the trigger, which the desktop may have chosen itself.
    Bound(String),
    /// The portal is missing or refused.
    Unavailable(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceShortcuts {
    pub mute: Option<Chord>,
    pub deafen: Option<Chord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceBackground {
    Off,
    Binding,
    Bound {
        mute: Option<String>,
        deafen: Option<String>,
    },
    Unavailable(String),
}

const SHORTCUT_PTT: &str = "push-to-talk";
const SHORTCUT_MUTE: &str = "toggle-mute";
const SHORTCUT_DEAFEN: &str = "toggle-deafen";
const CALL: Duration = Duration::from_secs(10);
/// Binding may wait on a dialog.
const DIALOG: Duration = Duration::from_secs(600);
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// The name of our desktop file.
const APP_ID: &str = "houki";
const MISSING: &str = "This desktop has no global shortcuts portal.";
const FAILED: &str = "The desktop couldn’t set up global shortcuts.";
const REFUSED: &str = "The desktop didn’t allow the shortcut.";
const LOST: &str = "The desktop ended the shortcut.";

#[derive(Clone, Default, PartialEq, Eq)]
struct Wanted {
    ptt: Option<u16>,
    voice: VoiceShortcuts,
}

struct Preferred {
    id: &'static str,
    description: &'static str,
    trigger: Option<String>,
}

impl Wanted {
    fn preferred(&self) -> Vec<Preferred> {
        let mut shortcuts = Vec::new();
        if let Some(key) = self.ptt {
            shortcuts.push(Preferred {
                id: SHORTCUT_PTT,
                description: "Push to talk",
                trigger: trigger(key),
            });
        }
        for (id, description, chord) in [
            (SHORTCUT_MUTE, "Toggle microphone", &self.voice.mute),
            (SHORTCUT_DEAFEN, "Toggle deafen", &self.voice.deafen),
        ] {
            if let Some(chord) = chord {
                shortcuts.push(Preferred {
                    id,
                    description,
                    trigger: chord_trigger(chord),
                });
            }
        }
        shortcuts
    }

    fn publish(&self, ptt: Background, voice: VoiceBackground) {
        STATUS.send_replace(if self.ptt.is_some() {
            ptt
        } else {
            Background::Off
        });
        VOICE_STATUS.send_replace(if self.voice == VoiceShortcuts::default() {
            VoiceBackground::Off
        } else {
            voice
        });
    }

    fn unavailable(&self, why: &str) {
        self.publish(
            Background::Unavailable(why.into()),
            VoiceBackground::Unavailable(why.into()),
        );
        // A missing portal is said under push to talk too, which is not probed while anything
        // is wanted.
        if why == MISSING {
            STATUS.send_replace(Background::Unavailable(why.into()));
        }
    }

    fn bound(&self, shortcuts: &[Shortcut]) {
        let description = |id| {
            shortcuts
                .iter()
                .find(|s| s.id() == id)
                .map(|s| s.trigger_description().to_owned())
        };
        let ptt = description(SHORTCUT_PTT)
            .map(Background::Bound)
            .unwrap_or_else(|| {
                HELD.store(false, Ordering::SeqCst);
                Background::Unavailable(REFUSED.into())
            });
        let mute = self
            .voice
            .mute
            .as_ref()
            .and_then(|_| description(SHORTCUT_MUTE));
        let deafen = self
            .voice
            .deafen
            .as_ref()
            .and_then(|_| description(SHORTCUT_DEAFEN));
        let voice = if mute.is_none() && deafen.is_none() {
            VoiceBackground::Unavailable(REFUSED.into())
        } else {
            VoiceBackground::Bound { mute, deafen }
        };
        self.publish(ptt, voice);
    }

    fn activate(&self, id: &str) {
        let action = match id {
            SHORTCUT_PTT if self.ptt.is_some() => {
                HELD.store(true, Ordering::SeqCst);
                return;
            }
            SHORTCUT_MUTE if self.voice.mute.is_some() => Action::MuteVoice,
            SHORTCUT_DEAFEN if self.voice.deafen.is_some() => Action::DeafenVoice,
            _ => return,
        };
        if let Some(sender) = ACTIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            let _ = sender.send(action);
        }
    }
}

enum Command {
    Probe,
    Bind(Wanted),
}

static HELD: AtomicBool = AtomicBool::new(false);
static STATUS: LazyLock<watch::Sender<Background>> =
    LazyLock::new(|| watch::Sender::new(Background::Off));
static COMMANDS: OnceLock<mpsc::UnboundedSender<Command>> = OnceLock::new();
static WANTED: LazyLock<Mutex<Wanted>> = LazyLock::new(Default::default);
static VOICE_STATUS: LazyLock<watch::Sender<VoiceBackground>> =
    LazyLock::new(|| watch::Sender::new(VoiceBackground::Off));
static ACTIONS: Mutex<Option<mpsc::UnboundedSender<Action>>> = Mutex::new(None);

pub fn voice_background() -> watch::Receiver<VoiceBackground> {
    VOICE_STATUS.subscribe()
}

pub fn subscribe_voice_actions() -> mpsc::UnboundedReceiver<Action> {
    let (tx, rx) = mpsc::unbounded_channel();
    *ACTIONS.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
    rx
}

pub(super) fn held() -> bool {
    HELD.load(Ordering::SeqCst)
}

/// The state of the background shortcut, and its changes.
pub fn background() -> watch::Receiver<Background> {
    STATUS.subscribe()
}

fn send(command: Command) {
    let commands = COMMANDS.get_or_init(|| {
        let (sender, receiver) = mpsc::unbounded_channel();
        let _ = std::thread::Builder::new()
            .name("houki-shortcut".into())
            .spawn(move || async_io::block_on(serve(receiver)));
        sender
    });
    if let Err(error) = commands.send(command) {
        match error.0 {
            Command::Bind(wanted) => wanted.unavailable(MISSING),
            Command::Probe => {
                STATUS.send_replace(Background::Unavailable(MISSING.into()));
            }
        }
    }
}

/// Asks only whether the portal is there, so preferences can say before anything is bound.
/// Does nothing off Wayland.
pub fn probe_background() {
    // A probe sent behind a binding would end it.
    let wanted = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
    if *wanted == Wanted::default() && super::is_wayland() && *STATUS.borrow() == Background::Off {
        send(Command::Probe);
    }
}

/// Binds the shortcut for `key`, or lets it go. Does nothing off Wayland.
pub fn set_background(key: Option<u16>) {
    update(|wanted| wanted.ptt = key);
}

pub fn set_voice_shortcuts(mut voice: VoiceShortcuts) {
    voice.mute = voice.mute.filter(|chord| !chord.is_empty());
    voice.deafen = voice.deafen.filter(|chord| !chord.is_empty());
    update(|wanted| wanted.voice = voice);
}

/// Lets every shortcut go at once. Binding only some of them on the way out would make the
/// desktop forget the keys chosen for the rest.
pub fn release_shortcuts() {
    *ACTIONS.lock().unwrap_or_else(PoisonError::into_inner) = None;
    update(|wanted| *wanted = Wanted::default());
}

fn update(edit: impl FnOnce(&mut Wanted)) {
    let mut wanted = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
    let mut next = wanted.clone();
    edit(&mut next);
    if next == *wanted || (next != Wanted::default() && !super::is_wayland()) {
        return;
    }
    *wanted = next.clone();
    HELD.store(false, Ordering::SeqCst);
    send(Command::Bind(next));
}

async fn serve(mut commands: mpsc::UnboundedReceiver<Command>) {
    let mut next = commands.recv().await;
    while let Some(command) = next {
        HELD.store(false, Ordering::SeqCst);
        match command {
            Command::Probe => {
                let absent = match within(CALL, zbus::Connection::session()).await {
                    Some(connection) => absent(&connection).await,
                    None => true,
                };
                STATUS.send_replace(if absent {
                    Background::Unavailable(MISSING.into())
                } else {
                    Background::Off
                });
            }
            Command::Bind(wanted) => {
                wanted.publish(Background::Binding, VoiceBackground::Binding);
                let mut preferred = wanted.preferred();
                if !preferred.is_empty() {
                    let mut result = listen(&wanted, &preferred, &mut commands).await;
                    // Declining the voice keys can refuse push to talk with them, so that is
                    // asked for again on its own.
                    let alone = matches!(result, Err(REFUSED))
                        && wanted.ptt.is_some()
                        && wanted.voice != VoiceShortcuts::default();
                    if alone {
                        wanted.publish(
                            Background::Binding,
                            VoiceBackground::Unavailable(REFUSED.into()),
                        );
                        preferred.retain(|p| p.id == SHORTCUT_PTT);
                        result = listen(&wanted, &preferred, &mut commands).await;
                    }
                    match result {
                        Ok(command) => {
                            next = command;
                            continue;
                        }
                        Err(problem) if alone => wanted.publish(
                            Background::Unavailable(problem.into()),
                            VoiceBackground::Unavailable(REFUSED.into()),
                        ),
                        Err(problem) => wanted.unavailable(problem),
                    }
                }
            }
        }
        next = commands.recv().await;
    }
}

async fn within<T, E>(limit: Duration, work: impl Future<Output = Result<T, E>>) -> Option<T> {
    future::or(async { work.await.ok() }, async {
        async_io::Timer::after(limit).await;
        None
    })
    .await
}

/// Names us to the portal, as a client outside a sandbox may have no app id otherwise. It has
/// to come before any other portal call on the connection. Older portals lack it.
async fn register(connection: &zbus::Connection) {
    let options = HashMap::<&str, zbus::Variant<'_>>::new();
    let _ = within(
        CALL,
        connection.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &(APP_ID, options),
        ),
    )
    .await;
}

/// Whether there is no shortcuts portal at all, as opposed to one that fails.
async fn absent(connection: &zbus::Connection) -> bool {
    let read = async {
        let version = connection
            .call_method(
                Some(PORTAL),
                PORTAL_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.freedesktop.portal.GlobalShortcuts", "version"),
            )
            .await;
        use zbus::fdo::Error as Reply;
        matches!(version, Err(zbus::Error::FDO(error)) if matches!(
            *error,
            Reply::ServiceUnknown(_)
                | Reply::NameHasNoOwner(_)
                | Reply::UnknownObject(_)
                | Reply::UnknownInterface(_)
                | Reply::UnknownMethod(_)
                | Reply::UnknownProperty(_)
                // What GLib says of an interface it does not have.
                | Reply::InvalidArgs(_)
        ))
    };
    future::or(read, async {
        async_io::Timer::after(CALL).await;
        false
    })
    .await
}

/// Holds the binding of `preferred` until another command arrives, which it returns.
async fn listen(
    wanted: &Wanted,
    preferred: &[Preferred],
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<Option<Command>, &'static str> {
    let connection = within(CALL, zbus::Connection::session())
        .await
        .ok_or(MISSING)?;
    register(&connection).await;
    if absent(&connection).await {
        return Err(MISSING);
    }
    let portal = within(CALL, GlobalShortcuts::with_connection(connection.clone()))
        .await
        .ok_or(FAILED)?;
    let session = within(CALL, portal.create_session(Default::default()))
        .await
        .ok_or(FAILED)?;
    let result = async {
        // Listening starts before binding, so no press is missed.
        let mut pressed = within(CALL, portal.receive_activated())
            .await
            .ok_or(FAILED)?;
        let mut released = within(CALL, portal.receive_deactivated())
            .await
            .ok_or(FAILED)?;
        let mut changed = within(CALL, portal.receive_shortcuts_changed())
            .await
            .ok_or(FAILED)?;
        let mut closed = within(CALL, session.receive_closed()).await.ok_or(FAILED)?;
        // A portal that dies sends no release.
        let bus = within(CALL, zbus::fdo::DBusProxy::new(&connection))
            .await
            .ok_or(FAILED)?;
        let mut owners = within(
            CALL,
            bus.receive_name_owner_changed_with_args(&[(0, PORTAL)]),
        )
        .await
        .ok_or(FAILED)?;

        // Every session binds, even ids the desktop remembers: without it KDE grabs stale
        // keys or none.
        let bind = async {
            let desired: Vec<_> = preferred
                .iter()
                .map(|p| {
                    NewShortcut::new(p.id, p.description).preferred_trigger(p.trigger.as_deref())
                })
                .collect();
            let request = within(
                DIALOG,
                portal.bind_shortcuts(&session, &desired, None, BindShortcutsOptions::default()),
            )
            .await
            .ok_or(REFUSED)?;
            let response = request.response().map_err(|_| REFUSED)?;
            wanted.bound(response.shortcuts());
            Ok::<(), &str>(())
        };
        // A new configuration or a lost session also cancels an open dialog.
        tokio::select! {
            biased;
            next = commands.recv() => return Ok(next),
            _ = closed.next() => return Err(LOST),
            _ = owners.next() => return Err(LOST),
            result = bind => result?,
        }

        loop {
            // Presses are read before releases, so both waiting at once end released.
            tokio::select! {
                biased;
                next = commands.recv() => return Ok(next),
                _ = closed.next() => return Err(LOST),
                _ = owners.next() => return Err(LOST),
                event = pressed.next() => wanted.activate(event.ok_or(LOST)?.shortcut_id()),
                event = released.next() => {
                    if event.ok_or(LOST)?.shortcut_id() == SHORTCUT_PTT {
                        HELD.store(false, Ordering::SeqCst);
                    }
                }
                event = changed.next() => wanted.bound(event.ok_or(LOST)?.shortcuts()),
            }
        }
    }
    .await;
    HELD.store(false, Ordering::SeqCst);
    let _ = within(CALL, session.close()).await;
    result
}

/// The key as the shortcuts specification writes a trigger: its xkb keysym name.
pub(super) fn trigger(key: u16) -> Option<String> {
    let name = match key {
        0x30..=0x39 | 0x41..=0x5A => {
            return Some(char::from(key as u8).to_ascii_lowercase().to_string());
        }
        0x60..=0x69 => return Some(format!("KP_{}", key - 0x60)),
        0x70..=0x87 => return Some(format!("F{}", key - 0x6F)),
        0x08 => "BackSpace",
        0x09 => "Tab",
        0x0C => "Clear",
        0x0D => "Return",
        0x13 => "Pause",
        0x14 => "Caps_Lock",
        0x1B => "Escape",
        0x20 => "space",
        0x21 => "Page_Up",
        0x22 => "Page_Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x29 => "Select",
        0x2A => "Print",
        0x2B => "Execute",
        0x2C => "Sys_Req",
        0x2D => "Insert",
        0x2E => "Delete",
        0x2F => "Help",
        0x5B => "Super_L",
        0x5C => "Super_R",
        0x5D => "Menu",
        0x5F => "XF86Sleep",
        0x6A => "KP_Multiply",
        0x6B => "KP_Add",
        0x6C => "KP_Separator",
        0x6D => "KP_Subtract",
        0x6E => "KP_Decimal",
        0x6F => "KP_Divide",
        0x90 => "Num_Lock",
        0x91 => "Scroll_Lock",
        0xA0 => "Shift_L",
        0xA1 => "Shift_R",
        0xA2 => "Control_L",
        0xA3 => "Control_R",
        0xA4 => "Alt_L",
        0xA5 => "Alt_R",
        0xA6 => "XF86Back",
        0xA7 => "XF86Forward",
        0xA8 => "XF86Refresh",
        0xA9 => "XF86Stop",
        0xAA => "XF86Search",
        0xAB => "XF86Favorites",
        0xAC => "XF86HomePage",
        0xAD => "XF86AudioMute",
        0xAE => "XF86AudioLowerVolume",
        0xAF => "XF86AudioRaiseVolume",
        0xB0 => "XF86AudioNext",
        0xB1 => "XF86AudioPrev",
        0xB2 => "XF86AudioStop",
        0xB3 => "XF86AudioPlay",
        0xB4 => "XF86Mail",
        0xB5 => "XF86AudioMedia",
        0xB6 => "XF86Launch0",
        0xB7 => "XF86Launch1",
        0xBA => "semicolon",
        0xBB => "equal",
        0xBC => "comma",
        0xBD => "minus",
        0xBE => "period",
        0xBF => "slash",
        0xC0 => "grave",
        0xDB => "bracketleft",
        0xDC => "backslash",
        0xDD => "bracketright",
        0xDE => "apostrophe",
        0xDF => "section",
        0xE2 => "less",
        _ => return None,
    };
    Some(name.into())
}

pub(super) fn chord_trigger(chord: &Chord) -> Option<String> {
    if chord.is_empty() || chord.is_multi() {
        return None;
    }
    let mut name = String::new();
    for (modifier, prefix) in [
        (Mods::CONTROL, "CTRL+"),
        (Mods::SHIFT, "SHIFT+"),
        (Mods::ALT, "ALT+"),
    ] {
        if chord.mods.contains(modifier) {
            name.push_str(prefix);
        }
    }
    name.push_str(&trigger(chord.key.virtual_key()?)?);
    Some(name)
}

#[cfg(test)]
mod tests;
