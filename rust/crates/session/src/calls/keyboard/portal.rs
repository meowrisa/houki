//! Push to talk in the background on Wayland: `org.freedesktop.portal.GlobalShortcuts`.
//! One thread, started only when asked for, sleeps on the bus between signals.

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::zbus;
use futures_lite::future;
use futures_util::StreamExt as _;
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

const SHORTCUT: &str = "push-to-talk";
const CALL: Duration = Duration::from_secs(10);
/// Binding may wait on a dialog.
const DIALOG: Duration = Duration::from_secs(600);
const MISSING: &str = "This desktop has no global shortcuts portal.";
const REFUSED: &str = "The desktop didn’t allow the shortcut.";
const LOST: &str = "The desktop ended the shortcut.";

enum Command {
    Probe,
    Bind(Option<u16>),
}

static HELD: AtomicBool = AtomicBool::new(false);
static STATUS: LazyLock<watch::Sender<Background>> =
    LazyLock::new(|| watch::Sender::new(Background::Off));
static COMMANDS: OnceLock<mpsc::UnboundedSender<Command>> = OnceLock::new();
static WANTED: Mutex<Option<u16>> = Mutex::new(None);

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
        let spawned = std::thread::Builder::new()
            .name("houki-shortcut".into())
            .spawn(move || async_io::block_on(serve(receiver)));
        if spawned.is_err() {
            publish(Background::Unavailable(MISSING.into()));
        }
        sender
    });
    let _ = commands.send(command);
}

/// Asks only whether the portal is there, so preferences can say before anything is bound.
/// Does nothing off Wayland.
pub fn probe_background() {
    // A probe sent behind a binding would end it.
    let wanted = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
    if wanted.is_none() && super::is_wayland() && *STATUS.borrow() == Background::Off {
        send(Command::Probe);
    }
}

/// Binds the shortcut for `key`, or lets it go. Does nothing off Wayland.
pub fn set_background(key: Option<u16>) {
    let mut wanted = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
    if *wanted == key || (key.is_some() && !super::is_wayland()) {
        return;
    }
    *wanted = key;
    // At once, not when the thread gets to it.
    HELD.store(false, Ordering::SeqCst);
    send(Command::Bind(key));
}

fn publish(state: Background) {
    STATUS.send_replace(state);
}

async fn serve(mut commands: mpsc::UnboundedReceiver<Command>) {
    let mut next = commands.recv().await;
    while let Some(command) = next {
        HELD.store(false, Ordering::SeqCst);
        next = match command {
            Command::Probe => {
                publish(match within(CALL, GlobalShortcuts::new()).await {
                    Some(_) => Background::Off,
                    None => Background::Unavailable(MISSING.into()),
                });
                commands.recv().await
            }
            Command::Bind(None) => {
                publish(Background::Off);
                commands.recv().await
            }
            Command::Bind(Some(key)) => {
                publish(Background::Binding);
                match listen(key, &mut commands).await {
                    Ok(next) => next,
                    Err(problem) => {
                        HELD.store(false, Ordering::SeqCst);
                        publish(Background::Unavailable(problem.into()));
                        commands.recv().await
                    }
                }
            }
        };
    }
}

async fn within<T, E>(limit: Duration, work: impl Future<Output = Result<T, E>>) -> Option<T> {
    future::or(async { work.await.ok() }, async {
        async_io::Timer::after(limit).await;
        None
    })
    .await
}

enum Signal {
    Command(Option<Command>),
    Key(bool),
    Gone,
}

/// Holds the binding until another command arrives, which it returns.
async fn listen(
    key: u16,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<Option<Command>, &'static str> {
    let connection = within(CALL, zbus::Connection::session())
        .await
        .ok_or(MISSING)?;
    let portal = within(CALL, GlobalShortcuts::with_connection(connection.clone()))
        .await
        .ok_or(MISSING)?;
    let session = within(CALL, portal.create_session(Default::default()))
        .await
        .ok_or(MISSING)?;
    let result = async {
        // Listening starts before binding, so no press is missed.
        let mut pressed = within(CALL, portal.receive_activated())
            .await
            .ok_or(MISSING)?;
        let mut released = within(CALL, portal.receive_deactivated())
            .await
            .ok_or(MISSING)?;
        let mut closed = within(CALL, session.receive_closed())
            .await
            .ok_or(MISSING)?;
        // A portal that dies sends no release.
        let bus = within(CALL, zbus::fdo::DBusProxy::new(&connection))
            .await
            .ok_or(MISSING)?;
        let mut owners = within(
            CALL,
            bus.receive_name_owner_changed_with_args(&[(0, "org.freedesktop.portal.Desktop")]),
        )
        .await
        .ok_or(MISSING)?;

        let shortcut =
            NewShortcut::new(SHORTCUT, "Push to talk").preferred_trigger(trigger(key).as_deref());
        let bind = async {
            let request = within(
                DIALOG,
                portal.bind_shortcuts(&session, &[shortcut], None, BindShortcutsOptions::default()),
            )
            .await
            .ok_or(REFUSED)?;
            let response = request.response().map_err(|_| REFUSED)?;
            let bound = response.shortcuts().iter().find(|s| s.id() == SHORTCUT);
            bound
                .map(|s| s.trigger_description().to_owned())
                .ok_or(REFUSED)
        };
        // A newer command ends a binding that is still waiting on a dialog.
        let outcome = future::or(async { Err(commands.recv().await) }, async {
            Ok(bind.await)
        });
        match outcome.await {
            Err(next) => return Ok(next),
            Ok(trigger) => publish(Background::Bound(trigger?)),
        }

        loop {
            // Presses are read before releases, so both waiting at once end released.
            let signal = future::or(
                async { Signal::Command(commands.recv().await) },
                future::or(
                    async {
                        match pressed.next().await {
                            Some(event) if event.shortcut_id() == SHORTCUT => Signal::Key(true),
                            Some(_) => Signal::Key(false),
                            None => Signal::Gone,
                        }
                    },
                    future::or(
                        async {
                            match released.next().await {
                                Some(_) => Signal::Key(false),
                                None => Signal::Gone,
                            }
                        },
                        future::or(
                            async {
                                closed.next().await;
                                Signal::Gone
                            },
                            async {
                                owners.next().await;
                                Signal::Gone
                            },
                        ),
                    ),
                ),
            )
            .await;
            match signal {
                Signal::Command(next) => return Ok(next),
                Signal::Key(down) => HELD.store(down, Ordering::SeqCst),
                Signal::Gone => return Err(LOST),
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
    Some(match key {
        0x70..=0x87 => format!("F{}", key - 0x6F),
        0xA0 => "Shift_L".into(),
        0xA1 => "Shift_R".into(),
        0xA2 => "Control_L".into(),
        0xA3 => "Control_R".into(),
        0xA5 => "Alt_R".into(),
        0x14 => "Caps_Lock".into(),
        0x13 => "Pause".into(),
        0x91 => "Scroll_Lock".into(),
        0x2D => "Insert".into(),
        0x60 => "KP_0".into(),
        0x6A => "KP_Multiply".into(),
        0x6F => "KP_Divide".into(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
