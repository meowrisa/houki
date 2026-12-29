//! Go Live, offline: the gateway join, H.264 packets, reports, and a publisher and a
//! viewer with real DAVE over a fake server. Pictures and codecs are synthetic.
//!
//! Covers stream gateway, transport, packet, and report checks.

#[allow(dead_code)]
#[path = "../it/support.rs"]
mod support;

mod alloc;
mod codec;
mod fuzz;
mod harness;
mod join;
mod packets;
mod perf;
mod session;
mod transport;
