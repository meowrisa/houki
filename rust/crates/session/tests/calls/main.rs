//! The call engine, offline: fake devices, keyboard, sounds and gateway, a local voice
//! server running real DAVE, and loopback sockets for the two-engine exchange.

#![cfg(any(windows, target_os = "linux"))]

mod cues;
mod e2e;
mod features;
mod gateway;
mod media;
mod recovery;
mod safety;
mod server;
mod streams;
mod support;
