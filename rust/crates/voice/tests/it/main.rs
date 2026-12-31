//! Offline voice, audio, DAVE, device, private call, and cue checks. Devices are fakes
//! (ignored checks aside: listing real endpoints, and a private sound server) and sockets
//! are memory or 127.0.0.1.

mod alloc;
mod call;
mod cues;
mod dave;
mod devices;
mod media;
#[cfg(target_os = "linux")]
mod pulse;
mod session;
mod support;
