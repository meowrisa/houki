//! Offline voice, audio, DAVE, device, private call, and cue checks. Devices are fakes
//! (one check only enumerates real endpoints) and sockets are memory or 127.0.0.1.

mod alloc;
mod call;
mod cues;
mod dave;
mod devices;
mod media;
mod session;
mod support;
