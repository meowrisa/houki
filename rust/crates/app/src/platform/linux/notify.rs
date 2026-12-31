//! Desktop notifications over `org.freedesktop.Notifications`. One stays per conversation,
//! a few at most, each replaced by the next message rather than stacked.

use aaacord_types::Id;
use futures_lite::{StreamExt as _, future};
use std::{collections::HashMap, collections::VecDeque};
use tokio::sync::mpsc;
use zbus::{
    MatchRule, MessageStream,
    message::Type,
    zvariant::{Structure, Value},
};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// Notifications kept on screen or in the server's list at once.
const MOST: usize = 3;

/// What comes back from the notification server.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// A notification was clicked; the room it was about, if any.
    Open(Option<Id>),
    /// Nothing took the notification.
    Unavailable,
}

struct Note {
    title: String,
    body: String,
    room: Option<Id>,
}

/// Sends from a thread of its own; dropping it ends the thread.
pub struct Notifier {
    notes: mpsc::UnboundedSender<Note>,
}

impl Notifier {
    pub fn start(events: mpsc::UnboundedSender<Event>) -> Option<Self> {
        let (notes, queue) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("houki-notify".into())
            .spawn(move || zbus::block_on(run(queue, events)))
            .ok()?;
        Some(Self { notes })
    }

    pub fn show(&self, title: String, body: String, room: Option<Id>) {
        let _ = self.notes.send(Note { title, body, room });
    }
}

/// Which server ids are ours, oldest first.
#[derive(Default)]
struct Slots(VecDeque<(Option<Id>, u32)>);

impl Slots {
    /// The id the next notification for `room` replaces, or 0 to add one.
    fn take(&mut self, room: &Option<Id>) -> u32 {
        let at = match self.0.iter().position(|(held, _)| held == room) {
            Some(at) => Some(at),
            None => (self.0.len() >= MOST).then_some(0),
        };
        at.and_then(|at| self.0.remove(at)).map_or(0, |(_, id)| id)
    }

    fn put(&mut self, room: Option<Id>, id: u32) {
        self.0.push_back((room, id));
    }

    fn room(&self, id: u32) -> Option<Option<Id>> {
        self.0
            .iter()
            .find(|(_, held)| *held == id)
            .map(|(room, _)| room.clone())
    }

    fn forget(&mut self, id: u32) {
        self.0.retain(|(_, held)| *held != id);
    }
}

/// Servers that take markup read the body as such, so what people wrote must not be.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

struct Server {
    conn: zbus::Connection,
    signals: MessageStream,
    markup: bool,
}

async fn server() -> zbus::Result<Server> {
    let conn = super::session_bus().await?;
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(SERVICE)?
        .path(PATH)?
        .build();
    let signals = MessageStream::for_match_rule(rule, &conn, Some(32)).await?;
    let capabilities: Vec<String> = conn
        .call_method(Some(SERVICE), PATH, Some(SERVICE), "GetCapabilities", &())
        .await?
        .body()
        .deserialize()?;
    let markup = capabilities.iter().any(|name| name == "body-markup");
    Ok(Server {
        conn,
        signals,
        markup,
    })
}

async fn send(server: &Server, note: &Note, replaces: u32) -> zbus::Result<u32> {
    let mut hints: HashMap<&str, Value<'_>> = HashMap::from([
        ("desktop-entry", Value::from("houki")),
        ("category", Value::from("im.received")),
        // Houki plays its own.
        ("suppress-sound", Value::from(true)),
    ]);
    if let Some(art) = super::app_icons(&[64]).pop() {
        let (width, height) = (art.width() as i32, art.height() as i32);
        let image = (width, height, width * 4, true, 8, 4, art.into_raw());
        hints.insert("image-data", Value::from(Structure::from(image)));
    }
    let body = if server.markup {
        escaped(&note.body)
    } else {
        note.body.clone()
    };
    let request = (
        "Houki",
        replaces,
        "houki",
        note.title.as_str(),
        body.as_str(),
        ["default", "Open"].as_slice(),
        hints,
        -1i32,
    );
    server
        .conn
        .call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &request)
        .await?
        .body()
        .deserialize()
}

enum Next {
    Note(Option<Note>),
    Signal(Option<zbus::Result<zbus::Message>>),
}

async fn run(mut queue: mpsc::UnboundedReceiver<Note>, events: mpsc::UnboundedSender<Event>) {
    let mut connected: Option<Server> = None;
    let mut slots = Slots::default();
    let mut told = false;
    loop {
        let next = match &mut connected {
            Some(server) => {
                future::or(async { Next::Note(queue.recv().await) }, async {
                    Next::Signal(server.signals.next().await)
                })
                .await
            }
            None => Next::Note(queue.recv().await),
        };
        match next {
            Next::Note(None) => break,
            Next::Note(Some(note)) => {
                if connected.is_none() && super::has_session_bus() {
                    connected = server().await.ok();
                }
                let sent = match &connected {
                    Some(server) => {
                        let replaces = slots.take(&note.room);
                        send(server, &note, replaces).await.ok()
                    }
                    None => None,
                };
                match sent {
                    Some(id) => slots.put(note.room, id),
                    None => {
                        // Tried again from the start next time.
                        connected = None;
                        if !std::mem::replace(&mut told, true) {
                            let _ = events.send(Event::Unavailable);
                        }
                    }
                }
            }
            Next::Signal(Some(Ok(signal))) => answer(&signal, &mut slots, &events),
            Next::Signal(_) => connected = None,
        }
    }
}

/// Acts on a signal about one of our own notifications; other programs' are ignored.
fn answer(signal: &zbus::Message, slots: &mut Slots, events: &mpsc::UnboundedSender<Event>) {
    let header = signal.header();
    let body = signal.body();
    match header.member().map(|member| member.as_str()) {
        Some("ActionInvoked") => {
            if let Ok((id, _)) = body.deserialize::<(u32, String)>()
                && let Some(room) = slots.room(id)
            {
                let _ = events.send(Event::Open(room));
            }
        }
        Some("ActivationToken") => {
            if let Ok((id, token)) = body.deserialize::<(u32, String)>()
                && slots.room(id).is_some()
            {
                super::window::offer_token(token);
            }
        }
        Some("NotificationClosed") => {
            if let Ok((id, _)) = body.deserialize::<(u32, u32)>() {
                slots.forget(id);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_shown_as_text() {
        assert_eq!(
            escaped("<b>a & b</b> <img src=x>"),
            "&lt;b&gt;a &amp; b&lt;/b&gt; &lt;img src=x&gt;"
        );
        assert_eq!(escaped("&lt;"), "&amp;lt;");
    }

    #[test]
    fn a_room_replaces_its_own_and_the_oldest_makes_way() {
        let room = |n: u32| Some(Id::from(n.to_string()));
        let mut slots = Slots::default();
        for n in 1..=3 {
            assert_eq!(slots.take(&room(n)), 0);
            slots.put(room(n), n * 10);
        }
        assert_eq!(slots.take(&room(2)), 20);
        slots.put(room(2), 20);
        // A fourth room takes over the oldest rather than adding one.
        assert_eq!(slots.take(&room(4)), 10);
        slots.put(room(4), 10);
        assert_eq!(slots.room(10), Some(room(4)));
        slots.forget(10);
        assert_eq!(slots.room(10), None);
        assert_eq!(slots.take(&room(5)), 0);
    }
}
