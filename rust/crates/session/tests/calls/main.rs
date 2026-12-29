//! The call engine, offline: fake devices, keyboard, sounds and gateway, a local voice
//! server running real DAVE, and loopback sockets for the two-engine exchange.

#![cfg(windows)]

mod cues;
mod e2e;
mod features;
mod media;
mod safety;
mod server;
mod streams;
mod support;
