//! Everything the engine reaches the outside world through, so tests replace all of it.

use super::player::{CuePlayer, DeviceCues};
use super::voice_socket::GuardedConnector;
use crate::transport::TransportGuard;
use aaacord_net::Error;
use aaacord_net::identity::Identity;
use aaacord_net::rest::Session;
use aaacord_net::transport::BoxFuture;
use aaacord_types::Id;
use aaacord_types::media::{ScreenCapture, VideoCodecs};
use aaacord_voice::dave::{Dave, DaveError};
use aaacord_voice::devices::AudioDevices;
use aaacord_voice::gateway::VoiceStateRequest;
use aaacord_voice::transport::{Connector, DatagramSocket, Opening, Udp};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::task::{Context, Poll};
use url::Url;

pub type SignalFuture = BoxFuture<'static, Result<(), Error>>;

/// Main-gateway requests for Go Live, opcodes 18, 20, 19 and 22. `Debug` shows ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamRequest {
    /// Publish into the current call; `guild: None` is a private call.
    Create {
        guild: Option<Id>,
        channel: Id,
    },
    Watch {
        key: String,
    },
    Delete {
        key: String,
    },
    SetPaused {
        key: String,
        paused: bool,
    },
}

/// The main-gateway and REST actions a call needs. Each is sent once and never retried.
pub trait CallSignal: Send + Sync + 'static {
    /// Main gateway opcode 4.
    fn voice_state(&self, request: VoiceStateRequest) -> SignalFuture;
    /// `POST channels/{channel}/call/ring`.
    fn ring(&self, channel: Id) -> SignalFuture;
    /// `POST channels/{channel}/call/stop-ringing`.
    fn stop_ringing(&self, channel: Id) -> SignalFuture;
    fn stream(&self, request: StreamRequest) -> SignalFuture;
}

/// The live account.
pub struct SessionSignal(pub Arc<Session>);

impl CallSignal for SessionSignal {
    fn voice_state(&self, request: VoiceStateRequest) -> SignalFuture {
        let session = self.0.clone();
        Box::pin(async move {
            session
                .voice_state(
                    request.guild.as_deref(),
                    request.channel.as_deref(),
                    request.self_mute,
                    request.self_deaf,
                )
                .await
        })
    }

    fn ring(&self, channel: Id) -> SignalFuture {
        let session = self.0.clone();
        Box::pin(async move { session.ring(&channel).await })
    }

    fn stop_ringing(&self, channel: Id) -> SignalFuture {
        let session = self.0.clone();
        Box::pin(async move { session.decline(&channel).await })
    }

    fn stream(&self, request: StreamRequest) -> SignalFuture {
        let session = self.0.clone();
        Box::pin(async move {
            match request {
                StreamRequest::Create { guild, channel } => {
                    session.stream_create(guild.as_deref(), &channel).await
                }
                StreamRequest::Watch { key } => session.stream_watch(&key).await,
                StreamRequest::Delete { key } => session.stream_delete(&key).await,
                StreamRequest::SetPaused { key, paused } => {
                    session.stream_set_paused(&key, paused).await
                }
            }
        })
    }
}

/// Whether a key is held, as far as the system tells. Asked only while push to talk needs it.
pub trait KeyState: Send {
    fn down(&mut self, virtual_key: u16) -> bool;
}

/// `GetAsyncKeyState`, as the C# client polls it; on Linux, [`super::keyboard`].
pub struct GlobalKeys;

impl KeyState for GlobalKeys {
    #[cfg(windows)]
    fn down(&mut self, virtual_key: u16) -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: a query with no preconditions.
        unsafe { GetAsyncKeyState(i32::from(virtual_key)) < 0 }
    }

    #[cfg(target_os = "linux")]
    fn down(&mut self, virtual_key: u16) -> bool {
        super::keyboard::down(virtual_key)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn down(&mut self, _: u16) -> bool {
        false
    }
}

pub type ConnectorFactory = Box<dyn FnMut() -> Box<dyn Connector> + Send>;
pub type DatagramFactory = Box<dyn FnMut() -> Box<dyn DatagramSocket> + Send>;
pub type DaveLoader = Box<dyn FnMut() -> Result<Dave, DaveError> + Send>;

pub struct CallDeps {
    /// An offline guard refuses a call before anything else is built.
    pub guard: Arc<TransportGuard>,
    pub connector: ConnectorFactory,
    pub datagrams: DatagramFactory,
    pub devices: Arc<dyn AudioDevices>,
    pub dave: DaveLoader,
    pub keys: Box<dyn KeyState>,
    pub cues: Box<dyn CuePlayer>,
    /// Screen and system-sound capture for previews and shares.
    pub capture: Arc<dyn ScreenCapture>,
    pub codecs: Arc<dyn VideoCodecs>,
    pub signal: Arc<dyn CallSignal>,
}

impl CallDeps {
    /// Real devices, sockets, keyboard, sounds, capture and codecs. Building them opens and
    /// lists nothing. Tests must
    /// not use this.
    #[cfg(any(windows, target_os = "linux"))]
    // The codecs are a unit struct on Linux only.
    #[cfg_attr(target_os = "linux", allow(clippy::default_constructed_unit_structs))]
    pub fn production(
        guard: Arc<TransportGuard>,
        identity: Arc<Identity>,
        signal: Arc<dyn CallSignal>,
    ) -> Self {
        let devices: Arc<dyn AudioDevices> = Arc::new(aaacord_voice::devices::SystemAudio);
        let socket_guard = guard.clone();
        Self {
            guard,
            connector: Box::new(move || {
                Box::new(GuardedConnector::new(
                    socket_guard.clone(),
                    identity.clone(),
                ))
            }),
            datagrams: Box::new(|| Box::new(Udp::default())),
            cues: Box::new(DeviceCues::new(devices.clone())),
            devices,
            dave: Box::new(Dave::load_beside_executable),
            keys: Box::new(GlobalKeys),
            capture: Arc::new(aaacord_video::SystemCapture::new()),
            codecs: Arc::new(aaacord_video::SystemCodecs::default()),
            signal,
        }
    }
}

/// [`aaacord_voice::transport::run`] is generic; these carry the boxed values into it.
pub(super) struct AnyConnector(pub Box<dyn Connector>);

impl Connector for AnyConnector {
    fn open(&mut self, url: &Url) -> Opening {
        self.0.open(url)
    }
}

pub(super) struct AnyDatagrams(pub Box<dyn DatagramSocket>);

impl DatagramSocket for AnyDatagrams {
    fn connect(&mut self, address: SocketAddr) -> io::Result<()> {
        self.0.connect(address)
    }

    fn poll_send(&mut self, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        self.0.poll_send(cx, data)
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>> {
        self.0.poll_recv(cx, buffer)
    }
}

// Only referenced by `production`.
#[cfg(not(any(windows, target_os = "linux")))]
#[allow(dead_code)]
type Unused = (GuardedConnector, DeviceCues, Udp, Identity);
