//! A small PulseAudio native-protocol client, for PulseAudio and PipeWire's
//! pipewire-pulse. Nothing links to libpulse: the wire format comes from the pure Rust
//! `pulseaudio` crate, whose own client has no time limits and drops the events that
//! say a stream was killed or moved.
//!
//! A [`Client`] is one connection used by one thread. Requests are time limited; after
//! [`Client::listen`] reads wait for the server until a [`Closer`] ends the connection.
#![cfg(target_os = "linux")]

use protocol::{Command, CommandReply, Prop, Props, PulseError};
use std::collections::VecDeque;
use std::ffi::CString;
use std::io::{self, Cursor, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub use pulseaudio::protocol;

/// How long any one answer may take.
const LIMIT: Duration = Duration::from_secs(5);
/// Some are answered only once the server has caught up: our name after it has learnt of
/// everything there is, a stream after it is linked. On a busy computer or with a sleeping
/// device that takes seconds.
const SLOW_LIMIT: Duration = Duration::from_secs(10);
/// Larger than any message or audio block the server sends.
const MAX_PACKET: u32 = 4 * 1024 * 1024;
/// Set on every connection and stream, so our own sound is told apart even where
/// process ids are namespaced.
const TOKEN_KEY: &std::ffi::CStr = c"houki.process";

#[derive(Debug)]
pub enum Error {
    /// The connection is unusable.
    Io(io::Error),
    /// The server refused one request; the connection goes on.
    Server(PulseError),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "sound server: {error}"),
            Self::Server(error) => write!(f, "sound server refused: {error:?}"),
        }
    }
}

fn invalid() -> Error {
    Error::Io(io::ErrorKind::InvalidData.into())
}

#[allow(clippy::large_enum_variant)] // Handled at once; audio is the common one.
pub enum Packet {
    /// Audio of the record stream on this channel.
    Data(u32, Vec<u8>),
    /// Something the server says unasked.
    Event(Command),
    /// The answer to request `seq`.
    Reply(u32, Result<Vec<u8>, PulseError>),
}

/// The socket of the user's server, as libpulse finds it. `None` also for servers only
/// reachable over the network.
pub fn server() -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let path = if let Some(list) = env("PULSE_SERVER") {
        unix_server(list.to_str()?)?
    } else if let Some(folder) = env("PULSE_RUNTIME_PATH") {
        PathBuf::from(folder).join("native")
    } else {
        PathBuf::from(env("XDG_RUNTIME_DIR")?).join("pulse/native")
    };
    path.exists().then_some(path)
}

/// [`server`] if something is listening there.
pub fn reachable() -> Option<PathBuf> {
    server().filter(|path| open(path).is_ok())
}

/// The first local socket of a `PULSE_SERVER` list.
fn unix_server(list: &str) -> Option<PathBuf> {
    list.split_whitespace().find_map(|entry| {
        // `{machine-id}` restricts an entry to one machine; ours is the only one here.
        let entry = entry.split_once('}').map_or(entry, |(_, rest)| rest);
        let path = entry.strip_prefix("unix:").unwrap_or(entry);
        path.starts_with('/').then(|| PathBuf::from(path))
    })
}

fn cookie() -> Vec<u8> {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let home = env("HOME");
    [
        env("PULSE_COOKIE"),
        env("XDG_CONFIG_HOME").map(|folder| folder.join("pulse/cookie")),
        home.as_ref().map(|home| home.join(".config/pulse/cookie")),
        home.map(|home| home.join(".pulse-cookie")),
    ]
    .into_iter()
    .flatten()
    .find_map(|path| {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(257)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() == 256).then_some(bytes)
    })
    // The server also accepts the same user by the socket's credentials.
    .unwrap_or_else(|| vec![0; 256])
}

/// Connects without ever waiting: a unix socket accepts at once or, when a hung server
/// has let its backlog fill, fails.
fn open(path: &Path) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if bytes.len() >= address.sun_path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (into, byte) in address.sun_path.iter_mut().zip(bytes) {
        *into = *byte as libc::c_char;
    }
    // SAFETY: no preconditions.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor that nothing else owns.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: the address is initialised and the length is its own.
    let connected = unsafe {
        libc::connect(
            socket.as_raw_fd(),
            (&raw const address).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if connected != 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = UnixStream::from(socket);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_nanos());
        format!("{}-{now}", std::process::id())
    })
}

fn text(value: &str) -> CString {
    CString::new(value.replace('\0', "")).unwrap_or_default()
}

/// Properties of a stream: `name` as desktops list it, and its role if it has one.
pub fn stream_props(name: &str, role: Option<&str>) -> Props {
    let mut props = Props::new();
    props.set(Prop::MediaName, text(name));
    if let Some(role) = role {
        props.set(Prop::MediaRole, text(role));
    }
    props.set_bytes(TOKEN_KEY, text(token()).as_bytes_with_nul());
    props
}

/// A property as text.
pub fn prop<'a>(props: &'a Props, key: &std::ffi::CStr) -> Option<&'a str> {
    let value = props.get_bytes(key)?;
    let value = value.strip_suffix(&[0]).unwrap_or(value);
    std::str::from_utf8(value).ok()
}

/// Whether a stream or client with these properties is this process.
pub fn is_own(props: &Props) -> bool {
    prop(props, TOKEN_KEY) == Some(token())
        || prop(props, c"application.process.id") == Some(&std::process::id().to_string())
}

/// Ends a connection from another thread, waking its reader.
pub struct Closer(UnixStream);

impl Closer {
    pub fn close(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

pub struct Client {
    socket: UnixStream,
    version: u16,
    seq: u32,
    /// Packets that arrived while a request was answered.
    queued: VecDeque<Packet>,
    /// This connection's client index.
    index: u32,
}

impl Client {
    pub fn connect(server: &Path) -> Result<Self, Error> {
        let socket = open(server)?;
        socket.set_read_timeout(Some(LIMIT))?;
        socket.set_write_timeout(Some(LIMIT))?;
        let mut client = Self {
            socket,
            version: protocol::MAX_VERSION,
            seq: 0,
            queued: VecDeque::new(),
            index: 0,
        };
        let auth: protocol::AuthReply = client.request(&Command::Auth(protocol::AuthParams {
            version: protocol::MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie: cookie(),
        }))?;
        client.version = protocol::MAX_VERSION.min(auth.version);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, c"Houki");
        props.set(Prop::ApplicationIconName, c"houki");
        props.set(
            Prop::ApplicationProcessId,
            text(&std::process::id().to_string()),
        );
        props.set_bytes(TOKEN_KEY, text(token()).as_bytes_with_nul());
        let named: protocol::SetClientNameReply = client.request(&Command::SetClientName(props))?;
        client.index = named.client_id;
        Ok(client)
    }

    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn closer(&self) -> Result<Closer, Error> {
        Ok(Closer(self.socket.try_clone()?))
    }

    /// From here [`Client::next`] waits as long as it takes.
    pub fn listen(&self) -> Result<(), Error> {
        Ok(self.socket.set_read_timeout(None)?)
    }

    /// Sends without waiting and returns the request's number.
    pub fn send(&mut self, command: &Command) -> Result<u32, Error> {
        self.seq += 1;
        let mut message = Vec::new();
        protocol::write_command_message(&mut message, self.seq, command, self.version)
            .map_err(|_| invalid())?;
        self.socket.write_all(&message)?;
        Ok(self.seq)
    }

    /// Audio for the playback stream on `channel`.
    pub fn write(&mut self, channel: u32, audio: &[u8]) -> Result<(), Error> {
        let mut message = Vec::with_capacity(protocol::DESCRIPTOR_SIZE + audio.len());
        protocol::write_memblock(&mut message, channel, audio, 0).map_err(|_| invalid())?;
        Ok(self.socket.write_all(&message)?)
    }

    /// The body of a reply.
    pub fn parse<R: CommandReply>(&self, body: &[u8]) -> Result<R, Error> {
        protocol::TagStructReader::new(&mut Cursor::new(body), self.version)
            .read::<R>()
            .map_err(|_| invalid())
    }

    fn answer(&mut self, command: &Command) -> Result<Vec<u8>, Error> {
        let slow = matches!(
            command,
            Command::SetClientName(_)
                | Command::CreatePlaybackStream(_)
                | Command::CreateRecordStream(_)
        );
        // All come before `listen`, so the usual limit is what to go back to.
        if slow {
            self.socket.set_read_timeout(Some(SLOW_LIMIT))?;
        }
        let answer = self.wait(command, if slow { SLOW_LIMIT } else { LIMIT });
        if slow {
            self.socket.set_read_timeout(Some(LIMIT))?;
        }
        answer
    }

    fn wait(&mut self, command: &Command, limit: Duration) -> Result<Vec<u8>, Error> {
        let seq = self.send(command)?;
        let deadline = Instant::now() + limit;
        loop {
            match self.read()? {
                Packet::Reply(to, answer) if to == seq => return answer.map_err(Error::Server),
                other => self.queued.push_back(other),
            }
            // A chatty server does not extend the limit.
            if Instant::now() > deadline {
                return Err(Error::Io(io::ErrorKind::TimedOut.into()));
            }
        }
    }

    pub fn request<R: CommandReply>(&mut self, command: &Command) -> Result<R, Error> {
        let body = self.answer(command)?;
        self.parse(&body)
    }

    /// A request answered with nothing.
    pub fn ack(&mut self, command: &Command) -> Result<(), Error> {
        self.answer(command).map(drop)
    }

    /// The next packet, in the order it came.
    #[allow(clippy::should_implement_trait)] // Blocks and fails; not an iterator.
    pub fn next(&mut self) -> Result<Packet, Error> {
        match self.queued.pop_front() {
            Some(packet) => Ok(packet),
            None => self.read(),
        }
    }

    fn read(&mut self) -> Result<Packet, Error> {
        loop {
            let mut header = [0; protocol::DESCRIPTOR_SIZE];
            self.socket.read_exact(&mut header)?;
            let header = protocol::read_descriptor(&mut &header[..]).map_err(|_| invalid())?;
            if header.length > MAX_PACKET {
                return Err(invalid());
            }
            let mut body = vec![0; header.length as usize];
            self.socket.read_exact(&mut body)?;
            if header.channel != u32::MAX {
                return Ok(Packet::Data(header.channel, body));
            }
            let mut cursor = Cursor::new(&body[..]);
            match Command::read_tag_prefixed(&mut cursor, self.version) {
                Ok((seq, Command::Reply)) => {
                    let at = cursor.position() as usize;
                    return Ok(Packet::Reply(seq, Ok(body.split_off(at))));
                }
                Ok((seq, Command::Error(error))) => return Ok(Packet::Reply(seq, Err(error))),
                Ok((_, command)) => return Ok(Packet::Event(command)),
                // A message this version of the protocol does not know.
                Err(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_servers_are_taken_from_the_list() {
        let found = |list| unix_server(list).map(|p| p.display().to_string());
        assert_eq!(found("unix:/run/a").as_deref(), Some("/run/a"));
        assert_eq!(found("/run/b").as_deref(), Some("/run/b"));
        assert_eq!(
            found("{abc}unix:/run/c tcp:host:4713").as_deref(),
            Some("/run/c")
        );
        assert_eq!(
            found("tcp:host:4713 unix:/run/d").as_deref(),
            Some("/run/d")
        );
        assert_eq!(found("tcp:host:4713"), None);
    }

    #[test]
    fn our_own_streams_are_recognised_by_token_or_process() {
        assert!(is_own(&stream_props("x", None)));
        let mut other = Props::new();
        assert!(!is_own(&other));
        other.set(Prop::ApplicationProcessId, c"1");
        assert!(!is_own(&other));
        other.set(
            Prop::ApplicationProcessId,
            text(&std::process::id().to_string()),
        );
        assert!(is_own(&other));
    }

    #[test]
    fn a_missing_server_is_an_error_at_once() {
        assert!(matches!(
            Client::connect(Path::new("/nonexistent/houki/pulse")),
            Err(Error::Io(_))
        ));
    }
}
