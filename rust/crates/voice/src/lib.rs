//! Voice calls and audio: DAVE encryption, the voice gateway and RTP transport, Opus,
//! microphone processing, devices, the call lifecycle, cues, voice memos and Go Live
//! streams.
//!
//! [`stream`] publishes or watches a screen share over a second connection; screen
//! capture and the video codecs are injected through `aaacord_types::media`.
//!
//! Wiring a call:
//! 1. [`call::Calls`] decides what should happen and returns [`call::Effect`]s.
//! 2. `Effect::Connect` starts [`transport::run`]; feed its status back with
//!    [`call::Calls::transport`] and its error with [`call::Calls::failed`].
//! 3. `Effect::Audio` goes to [`audio::AudioEngine::configure`], whose
//!    [`audio::AudioLink`] the transport reads.
//!
//! Nothing here logs, so tokens, key material and ids stay out of diagnostics.

pub mod audio;
pub mod call;
pub mod codec;
pub mod cues;
pub mod dave;
pub mod devices;
pub mod gateway;
pub mod memo;
pub mod output;
pub mod packets;
pub mod processing;
pub mod stream;
pub mod transport;
