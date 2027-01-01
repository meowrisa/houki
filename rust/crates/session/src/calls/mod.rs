//! The call engine: runs [`aaacord_voice::call::Calls`], its transport, audio and streams.
//!
//! One [`CallEngine`] belongs to one signed-in account. It is a single task that applies
//! every [`aaacord_voice::call::Effect`] synchronously; everything that can wait (gateway
//! writes, REST, the voice transport, memo encoding) runs beside it.
//!
//! Wiring, for the single-threaded Tokio actor in `app/src/live`:
//!
//! 1. Right after `SessionController::connect` succeeds, and before the actor awaits
//!    anything else:
//!    ```ignore
//!    let deps = CallDeps::production(guard, identity, Arc::new(SessionSignal(session.clone())));
//!    let (engine, calls, updates) = CallEngine::new(deps, CallSettings::new(&settings, &layout));
//!    session.set_voice_hook(Some(calls.voice_hook()));
//!    calls.focus(window_is_focused);
//!    tokio::spawn(engine.run());
//!    ```
//! 2. Forward every raw main-gateway event to [`CallHandle::gateway`], in order, before the
//!    reducer runs. `VOICE_STATE_UPDATE`, `VOICE_SERVER_UPDATE` and `STREAM_*` are ignored
//!    there: they arrive through the voice hook, ahead of any UI backlog.
//! 3. UI commands go to [`CallHandle::command`]; select on `updates.recv()` and hand each
//!    [`contract::CallUpdate`] to `CallCenter::apply`.
//! 4. Call [`CallHandle::focus`] on window activation changes, [`CallHandle::settings`] when
//!    settings or the layout change, and [`CallHandle::access`] when the permissions of a
//!    channel change or it disappears.
//! 5. Await [`CallHandle::shutdown`] **before** `SessionController::disconnect`, on sign-out,
//!    account switch, rejection and exit. Then drop the handle.
//! 6. The idle guard adds [`CallHandle::has_active_timer`].

pub mod contract;

mod capture;
mod deps;
mod engine;
mod events;
#[cfg(target_os = "linux")]
pub mod keyboard;
mod local;
mod playback;
mod player;
mod streams;
mod supervise;
mod updates;
mod view;
mod voice_socket;

pub use deps::{
    CallDeps, CallSignal, ConnectorFactory, DatagramFactory, DaveLoader, GlobalKeys, KeyState,
    SessionSignal, SignalFuture, StreamRequest,
};
pub use engine::{CallEngine, CallHandle, CallSettings, POLL_INTERVAL, TEST_LIMIT};
pub use player::{ALERT_LIMIT, CALL_LIMIT, CuePlayer, DeviceCues};
pub use updates::CallUpdates;
pub use voice_socket::GuardedConnector;
