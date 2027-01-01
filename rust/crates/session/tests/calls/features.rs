//! Push to talk, snapshots and levels, the idle guard, devices, the microphone test,
//! voice memos, sounds, streams and the production voice socket.

use crate::server::lock;
use crate::support::*;
use aaacord_net::Identity;
use aaacord_net::transport::{
    BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Socket, SocketReceiver,
    SocketSender, SocketTransport, TransportError, Transports,
};
use aaacord_session::calls::contract::{CallCmd, CallTarget, CallUpdate, Phase};
use aaacord_session::calls::{CuePlayer, DeviceCues, GuardedConnector};
use aaacord_session::transport::TransportGuard;
use aaacord_state::shortcuts::Key;
use aaacord_voice::audio::MicMode;
use aaacord_voice::cues::{Cue, CueSettings};
use aaacord_voice::devices::fake::FakeDevices;
use aaacord_voice::gateway::{SocketError, voice_endpoint};
use aaacord_voice::transport::{Connector, SignalMessage};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn loud() -> Vec<i16> {
    (0..960)
        .map(|i| (12_000.0 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin()) as i16)
        .collect()
}

fn levels(client: &mut Client) -> usize {
    client.drain();
    client
        .seen
        .iter()
        .filter(|u| matches!(u, CallUpdate::Levels(_)))
        .count()
}

fn talking(background: bool) -> Setup {
    let mut prefs = settings(MicMode::PushToTalk);
    prefs.voice.background_ptt = background;
    Setup {
        settings: prefs,
        ..Setup::default()
    }
}

#[tokio::test(start_paused = true)]
async fn push_to_talk_polls_only_when_it_has_to() {
    let server = server();
    let (mut me, mut peer) = pair(&server, talking(false)).await;
    let key: Key = settings(MicMode::PushToTalk).voice.talk_key;
    // Stored keys use Windows/legacy key numbers, not virtual-key codes.
    let virtual_key = key.talk_virtual_key().unwrap();

    // Unfocused without background push to talk: the keyboard is not read.
    me.keys.press(true);
    wait(1000).await;
    assert_eq!(me.keys.polls(), 0);
    assert_eq!(me.devices.mic(), None);

    me.send(CallCmd::Talk(true)).await;
    assert_eq!(me.devices.mic(), None, "not our window");
    me.calls.focus(true);
    wait(1000).await;
    assert_eq!(me.devices.mic(), None, "only a key event opens it");
    assert_eq!(me.keys.polls(), 0);
    me.send(CallCmd::Talk(true)).await;
    assert!(
        me.devices.mic().is_some(),
        "opens without waiting for a poll"
    );
    wait(100).await;
    assert!(me.call().unwrap().speaking);
    assert!(lock(&me.keys.asked).iter().all(|&k| k == virtual_key));
    let before = me.keys.polls();
    wait(800).await;
    let polls = me.keys.polls() - before;
    assert!((9..=11).contains(&polls), "80 ms interval, got {polls}");

    // Releasing cuts capture at once.
    me.send(CallCmd::Talk(false)).await;
    assert_eq!(me.devices.mic(), None);

    // A release that never reached the window is caught by the poll.
    me.send(CallCmd::Talk(true)).await;
    assert!(me.devices.mic().is_some());
    me.keys.press(false);
    wait(80).await;
    assert_eq!(me.devices.mic(), None);

    // Losing focus releases at once, without waiting for a poll.
    me.keys.press(true);
    me.send(CallCmd::Talk(true)).await;
    assert!(me.devices.mic().is_some());
    me.calls.focus(false);
    settle().await;
    assert_eq!(me.devices.mic(), None);

    // Muted: not polled.
    me.calls.focus(true);
    me.send(CallCmd::Mute(true)).await;
    let before = me.keys.polls();
    wait(1000).await;
    assert_eq!(me.keys.polls(), before);
    assert_eq!(me.devices.mic(), None);

    // No call: not polled.
    me.send(CallCmd::Leave).await;
    peer.send(CallCmd::Leave).await;
    let before = me.keys.polls();
    wait(1000).await;
    assert_eq!(me.keys.polls(), before);
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn background_push_to_talk_works_unfocused() {
    let server = server();
    let (me, _peer) = pair(&server, talking(true)).await;
    me.keys.press(true);
    wait(100).await;
    assert!(me.devices.mic().is_some());
}

#[tokio::test(start_paused = true)]
async fn an_idle_engine_has_no_timer_and_sends_nothing() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.drain();
    let sent = me.seen.len();
    me.send(CallCmd::Meters(true)).await;
    wait(60_000).await;
    me.drain();
    assert_eq!(me.seen.len(), sent);
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn levels_are_limited_and_only_sent_while_meters_show() {
    let server = server();
    let (mut me, peer) = pair(&server, Setup::default()).await;
    wait(1000).await;
    assert_eq!(levels(&mut me), 0);

    me.send(CallCmd::Meters(true)).await;
    let before = levels(&mut me);
    for _ in 0..50 {
        me.devices.speak(&loud());
        peer.devices.speak(&loud());
        wait(15).await;
    }
    // Fifty times 20 ms (15 ms plus settling) is one second.
    let sent = levels(&mut me) - before;
    assert!((8..=20).contains(&sent), "at most 20 Hz, got {sent}");
    let heard = me.seen.iter().any(|u| {
        matches!(u, CallUpdate::Levels(l) if l.microphone > 0
            && l.participants.iter().any(|(id, _)| &**id == PEER))
    });
    assert!(heard);

    me.send(CallCmd::Meters(false)).await;
    let before = levels(&mut me);
    wait(1000).await;
    assert_eq!(levels(&mut me), before);
}

#[tokio::test(start_paused = true)]
async fn snapshots_are_deduplicated_and_track_speaking() {
    let server = server();
    let (mut me, peer) = pair(&server, Setup::default()).await;
    wait(1000).await;
    let count = me.snapshots().len();
    wait(2000).await;
    assert_eq!(me.snapshots().len(), count);
    let all = me.snapshots();
    assert!(all.windows(2).all(|w| w[0] != w[1]));

    for _ in 0..10 {
        me.devices.speak(&loud());
        peer.devices.speak(&loud());
        wait(20).await;
    }
    let call = me.call().unwrap();
    assert!(call.speaking, "{call:?}");
    let ids: Vec<&str> = call.participants.iter().map(|p| &*p.id).collect();
    assert_eq!(ids, [ME, PEER]);
    assert!(call.participants.iter().all(|p| p.speaking), "{call:?}");
    for _ in 0..50 {
        me.devices.speak(&[0; 960]);
        peer.devices.speak(&[0; 960]);
        wait(20).await;
    }
    let call = me.call().unwrap();
    assert!(!call.speaking, "{call:?}");
    assert!(call.participants.iter().all(|p| !p.speaking), "{call:?}");
}

#[tokio::test(start_paused = true)]
async fn participants_carry_their_voice_state_and_saved_volume() {
    let server = server();
    let mut prefs = settings(MicMode::VoiceActivity);
    prefs.volumes.insert(PEER.into(), 60);
    let mut me = Client::with(
        &server,
        Setup {
            settings: prefs,
            ..Setup::default()
        },
    )
    .await;
    me.gateway(
        "PASSIVE_UPDATE_V2",
        json!({
            "guild_id": GUILD,
            "updated_voice_states": [
                { "user_id": PEER, "channel_id": ROOM, "self_deaf": true, "self_stream": true }
            ],
        }),
    )
    .await;
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    let call = me.call().unwrap();
    let ids: Vec<&str> = call.participants.iter().map(|p| &*p.id).collect();
    assert_eq!(ids, [ME, PEER]);
    let peer = &call.participants[1];
    assert!(peer.deafened && peer.streaming && !peer.muted);
    assert_eq!(peer.volume, 60);
    me.send(CallCmd::Volume {
        user: PEER.into(),
        percent: 500,
    })
    .await;
    assert_eq!(
        me.call().unwrap().participants[1].volume,
        aaacord_types::MAX_VOLUME
    );
}

#[tokio::test(start_paused = true)]
async fn devices_are_listed_without_the_system_default() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.send(CallCmd::ListDevices).await;
    me.drain();
    let Some(CallUpdate::Devices(devices)) = me.seen.last() else {
        panic!("devices");
    };
    let ids: Vec<&str> = devices.inputs.iter().map(|d| &*d.0).collect();
    assert_eq!(ids, ["fake-mic"]);
    let ids: Vec<&str> = devices.outputs.iter().map(|d| &*d.0).collect();
    assert_eq!(ids, ["fake-speakers"]);
    assert_eq!(me.devices.captures(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_microphone_test_loops_back_and_stops_by_itself() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.send(CallCmd::Meters(true)).await;
    me.send(CallCmd::TestMicrophone(true)).await;
    assert!(me.snapshot().testing_microphone);
    assert!(me.devices.mic().is_some() && me.devices.output().is_some());
    let mut heard = false;
    for _ in 0..30 {
        me.devices.speak(&loud());
        wait(20).await;
        let mut out = vec![0i16; 1920];
        me.devices.listen(&mut out);
        heard |= out.iter().any(|&s| s.unsigned_abs() > 500);
    }
    assert!(heard, "the microphone was not echoed");
    assert!(levels(&mut me) > 0);
    wait(60_000).await;
    assert!(!me.snapshot().testing_microphone);
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.output(), None);
    assert!(!me.calls.has_active_timer());
    assert!(me.signal.log().is_empty());

    // Joining stops a running test, and a test is refused during a call.
    me.send(CallCmd::TestMicrophone(true)).await;
    me.join(guild_room(ROOM)).await;
    assert!(!me.snapshot().testing_microphone);
    assert_eq!(me.devices.mic(), None);
    me.send(CallCmd::TestMicrophone(true)).await;
    assert!(
        me.failures()
            .contains(&"Leave voice before testing.".into())
    );
    assert_eq!(me.devices.mic(), None);
}

#[tokio::test(start_paused = true)]
async fn a_lost_device_fails_the_test() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.send(CallCmd::TestMicrophone(true)).await;
    me.devices.disconnect();
    settle().await;
    assert!(!me.snapshot().testing_microphone);
    assert_eq!(me.devices.output(), None);
    assert_eq!(me.failures().len(), 1);
}

fn memos(client: &mut Client) -> Vec<f64> {
    client.drain();
    client
        .seen
        .iter()
        .filter_map(|u| match u {
            CallUpdate::Memo { data, seconds, .. } => {
                assert!(data.starts_with(b"OggS"));
                Some(*seconds)
            }
            _ => None,
        })
        .collect()
}

async fn record(client: &mut Client, frames: usize) {
    client.send(CallCmd::RecordMemo).await;
    assert!(client.snapshot().recording_since.is_some());
    for _ in 0..frames {
        client.devices.speak(&loud());
    }
    settle().await;
}

/// Encoding runs on a blocking thread; paused time does not advance meanwhile.
async fn encoded(client: &mut Client) -> Vec<f64> {
    for _ in 0..1000 {
        wait(10).await;
        let found = memos(client);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

#[tokio::test(start_paused = true)]
async fn a_memo_records_finishes_and_cancels() {
    let server = server();
    let mut me = Client::new(&server).await;
    record(&mut me, 50).await;
    me.send(CallCmd::FinishMemo).await;
    assert_eq!(me.devices.mic(), None);
    assert!(me.snapshot().recording_since.is_none());
    let found = encoded(&mut me).await;
    assert_eq!(found.len(), 1);
    assert!((found[0] - 1.0).abs() < 0.1, "{found:?}");
    assert!(!me.calls.has_active_timer());

    record(&mut me, 50).await;
    me.send(CallCmd::CancelMemo).await;
    assert_eq!(me.devices.mic(), None);
    wait(5000).await;
    assert_eq!(memos(&mut me).len(), 1);

    // Too short.
    record(&mut me, 2).await;
    me.send(CallCmd::FinishMemo).await;
    for _ in 0..100 {
        wait(10).await;
    }
    assert!(
        me.failures()
            .contains(&"Could not prepare a memo. Record at least 0.2 seconds.".into())
    );
}

#[tokio::test(start_paused = true)]
async fn a_memo_stops_at_ninety_seconds_or_when_the_device_goes() {
    let server = server();
    let mut me = Client::new(&server).await;
    record(&mut me, 4600).await;
    let found = encoded(&mut me).await;
    assert_eq!(me.devices.mic(), None);
    assert!((found[0] - 90.0).abs() < 0.1, "{found:?}");

    record(&mut me, 50).await;
    me.devices.disconnect();
    for _ in 0..100 {
        wait(10).await;
    }
    assert_eq!(memos(&mut me).len(), 2);
    assert_eq!(me.devices.mic(), None);
}

#[tokio::test(start_paused = true)]
async fn memos_and_calls_exclude_each_other() {
    let server = server();
    let mut me = Client::new(&server).await;
    record(&mut me, 10).await;
    me.join(guild_room(ROOM)).await;
    assert_eq!(me.phase(), None);
    assert!(me.signal.log().is_empty());
    me.send(CallCmd::CancelMemo).await;
    me.join(guild_room(ROOM)).await;
    let captures = me.devices.captures();
    me.send(CallCmd::RecordMemo).await;
    assert!(me.snapshot().recording_since.is_none());
    assert_eq!(me.devices.captures(), captures);
    assert!(
        me.failures()
            .contains(&"Leave voice before recording a separate memo.".into())
    );
}

#[tokio::test(start_paused = true)]
async fn a_memo_never_survives_an_account_switch() {
    let server = server();
    let mut me = Client::new(&server).await;
    record(&mut me, 50).await;
    me.calls.shutdown().await;
    assert_eq!(me.devices.mic(), None);
    wait(5000).await;
    assert!(memos(&mut me).is_empty());

    // Nor one that was still being encoded.
    let mut me = Client::new(&server).await;
    record(&mut me, 4000).await;
    me.calls.command(CallCmd::FinishMemo);
    me.calls.shutdown().await;
    wait(5000).await;
    assert!(memos(&mut me).is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_microphone_is_reported() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.devices.unplug("");
    me.send(CallCmd::RecordMemo).await;
    assert!(me.snapshot().recording_since.is_none());
    me.send(CallCmd::TestMicrophone(true)).await;
    assert!(!me.snapshot().testing_microphone);
    assert_eq!(me.failures().len(), 2);
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_microphone_ends_the_call() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.devices.unplug("");
    me.join(guild_room(ROOM)).await;
    let mut peer = Client::with(
        &server,
        Setup {
            user: PEER,
            ..Setup::default()
        },
    )
    .await;
    peer.join(guild_room(ROOM)).await;
    wait(1000).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.output(), None);
    assert_eq!(me.failures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn message_sounds_respect_do_not_disturb_and_settings() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.calls.notify(Cue::Mention);
    settle().await;
    assert_eq!(me.cues.played(), [Cue::Mention]);
    let mut quiet = settings(MicMode::VoiceActivity);
    quiet.dnd = true;
    me.calls.settings(quiet.clone());
    me.calls.notify(Cue::Mention);
    me.gateway(
        "CALL_CREATE",
        json!({ "channel_id": DM, "voice_states": [{ "user_id": PEER }], "ringing": [ME] }),
    )
    .await;
    assert_eq!(me.cues.played(), [Cue::Mention]);
    quiet.dnd = false;
    quiet.sounds.message_pings = false;
    quiet.sounds.notify_sound = false;
    me.calls.settings(quiet);
    me.calls.notify(Cue::Ping);
    settle().await;
    assert!(!me.cues.played().contains(&Cue::Ping));
}

#[tokio::test(start_paused = true)]
async fn the_local_rehearsal_stays_closed_until_unmuted() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.join(CallTarget::Local).await;
    assert_eq!(me.phase(), Some(Phase::Ready));
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(me.devices.output(), None);
    me.send(CallCmd::Mute(false)).await;
    assert!(me.devices.mic().is_some());
    assert!(
        me.notices()
            .contains(&"Microphone on. Headphones recommended.".into())
    );
    me.devices.disconnect();
    settle().await;
    assert_eq!(me.phase(), None);
    assert!(me.signal.log().is_empty());
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 0);
}

#[test]
fn the_cue_player_plays_one_sound_at_a_time_and_closes_the_device() {
    let devices = FakeDevices::new();
    let mut player = DeviceCues::new(Arc::new(devices.clone()));
    let sound = |cue| CueSettings::default().preview(cue).unwrap();
    let until = |open: bool| {
        for _ in 0..500 {
            if devices.output().is_some() == open {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    // Nothing runs until there is a sound.
    player.stop_ring();
    assert_eq!(devices.output(), None);
    player.play(sound(Cue::Incoming), true);
    assert!(until(true));
    let mut out = vec![0i16; 9600];
    devices.listen(&mut out);
    assert!(out.iter().any(|&s| s != 0));
    player.stop_ring();
    assert!(until(false));
    // A short sound closes the device by itself.
    player.play(sound(Cue::Join), false);
    assert!(until(true));
    assert!(until(false));
    // A missing override plays the pack cue.
    let mut missing = sound(Cue::Join);
    missing.file = Some("does-not-exist.wav".into());
    player.play(missing, false);
    assert!(until(true));
    assert!(until(false));
}

#[test]
fn a_limited_cue_player_cuts_a_long_sound_short() {
    let devices = FakeDevices::new();
    let mut player = DeviceCues::new(Arc::new(devices.clone())).limited(Duration::from_millis(100));
    // A minute of 8 kHz 8-bit mono.
    let path = std::env::temp_dir().join(format!("houki-long-cue-{}.wav", std::process::id()));
    let mut file = aaacord_voice::cues::wave(Cue::Join, 100);
    file.truncate(44);
    for (at, value) in [(24, 8_000u32), (28, 8_000), (40, 480_000)] {
        file[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    (file[32], file[34]) = (1, 8);
    file.resize(44 + 480_000, 200);
    std::fs::write(&path, file).unwrap();
    let mut long = CueSettings::default().preview(Cue::Join).unwrap();
    long.file = Some(path.to_str().unwrap().into());
    let wait = |open: bool| {
        for _ in 0..1000 {
            if devices.output().is_some() == open {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("open: {open}");
    };
    player.play(long, false);
    wait(true);
    // Within ten seconds, not after the minute.
    wait(false);
    let _ = std::fs::remove_file(path);
}

// --- The production voice socket -------------------------------------------------------

#[derive(Default)]
struct Recorded {
    url: String,
    headers: Vec<(String, Option<String>)>,
    sent: Vec<Frame>,
    incoming: VecDeque<Frame>,
    connects: usize,
}

#[derive(Clone, Default)]
struct Recording(Arc<Mutex<Recorded>>);

struct NoHttp;

impl HttpTransport for NoHttp {
    fn send(
        &self,
        _: HttpRequest,
        _: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        panic!("no HTTP");
    }
}

const NAMES: [&str; 10] = [
    "User-Agent",
    "Origin",
    "Accept-Language",
    "Cache-Control",
    "Pragma",
    "Sec-CH-UA",
    "Sec-CH-UA-Mobile",
    "Sec-CH-UA-Platform",
    "Authorization",
    "Cookie",
];

impl SocketTransport for Recording {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        headers: Headers,
        _: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        let mut recorded = lock(&self.0);
        recorded.connects += 1;
        recorded.url = url.into();
        recorded.headers = NAMES
            .iter()
            .map(|name| ((*name).to_owned(), headers.get(name).map(str::to_owned)))
            .collect();
        let socket = Socket {
            sender: Box::new(self.clone()),
            receiver: Box::new(self.clone()),
        };
        Box::pin(async move { Ok(socket) })
    }
}

impl SocketSender for Recording {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        lock(&self.0).sent.push(frame);
        Box::pin(async { Ok(()) })
    }
}

impl SocketReceiver for Recording {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        let next = lock(&self.0).incoming.pop_front();
        Box::pin(async move {
            match next {
                Some(frame) => Ok(frame),
                None => std::future::pending().await,
            }
        })
    }
}

#[tokio::test]
async fn the_voice_socket_sends_the_browser_socket_headers() {
    let recording = Recording::default();
    lock(&recording.0).incoming.extend([
        Frame::Text("hello".into()),
        Frame::Binary(vec![0, 1, 25]),
        Frame::Close(4015),
    ]);
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        NoHttp,
        recording.clone(),
    )));
    let identity = Arc::new(Identity::with_system(
        "en-US".into(),
        "Europe/London".into(),
    ));
    let mut connector = GuardedConnector::new(guard, identity.clone());
    let url = voice_endpoint("example.discord.media:443").unwrap();
    let mut socket = connector.open(&url).await.unwrap();
    socket
        .send(SignalMessage::Text("out".into()))
        .await
        .unwrap();
    socket.send(SignalMessage::Binary(vec![26])).await.unwrap();
    assert!(matches!(socket.next().await, Some(Ok(SignalMessage::Text(t))) if t == "hello"));
    assert!(matches!(
        socket.next().await,
        Some(Ok(SignalMessage::Binary(_)))
    ));
    assert!(matches!(
        socket.next().await,
        Some(Err(SocketError::Closed(4015)))
    ));
    assert!(socket.next().await.is_none());

    let recorded = lock(&recording.0);
    assert_eq!(recorded.url, url.as_str());
    assert!(recorded.url.starts_with("wss://"));
    assert!(recorded.url.ends_with("v=8"));
    assert_eq!(recorded.sent.len(), 2);
    // Exactly what `ApplySocketHeaders` sends; no token or cookie.
    let expected = identity.socket_headers();
    for (name, value) in &recorded.headers {
        assert_eq!(value.as_deref(), expected.get(name), "{name}");
        let secret = matches!(name.as_str(), "Authorization" | "Cookie");
        assert_eq!(value.is_none(), secret, "{name}");
    }
}

#[tokio::test]
async fn the_voice_socket_refuses_offline_and_untrusted_hosts() {
    let identity = Arc::new(Identity::with_system(
        "en-US".into(),
        "Europe/London".into(),
    ));
    let guard = Arc::new(TransportGuard::offline());
    let mut connector = GuardedConnector::new(guard.clone(), identity.clone());
    let url = voice_endpoint("example.discord.media").unwrap();
    assert!(connector.open(&url).await.is_err());
    assert_eq!(guard.refused_attempts(), 1);
    assert!(!guard.real_attempted());

    let recording = Recording::default();
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        NoHttp,
        recording.clone(),
    )));
    let mut connector = GuardedConnector::new(guard, identity);
    for url in [
        "wss://example.com/?v=8",
        "ws://example.discord.media/?v=8",
        "wss://example.discord.media/",
        "wss://127.0.0.1/?v=8",
    ] {
        assert!(
            connector.open(&url.parse().unwrap()).await.is_err(),
            "{url}"
        );
    }
    assert_eq!(lock(&recording.0).connects, 0);
}

#[tokio::test(start_paused = true)]
async fn another_accounts_ready_discards_a_recording_and_a_test() {
    let server = server();
    let mut me = Client::new(&server).await;
    record(&mut me, 50).await;
    // The same account reconnecting keeps it.
    me.gateway("READY", ready_payload(ME)).await;
    assert!(me.devices.mic().is_some());
    me.gateway("READY", ready_payload("999")).await;
    assert_eq!(me.devices.mic(), None);
    assert!(me.snapshot().recording_since.is_none());
    me.send(CallCmd::FinishMemo).await;
    wait(5000).await;
    assert!(memos(&mut me).is_empty());

    me.send(CallCmd::TestMicrophone(true)).await;
    me.gateway("READY", ready_payload(ME)).await;
    assert!(!me.snapshot().testing_microphone);
    assert_eq!(me.devices.mic(), None);
}

// --- Memo playback ----------------------------------------------------------------------

async fn a_recording(client: &mut Client) -> std::sync::Arc<[u8]> {
    record(client, 25).await;
    client.send(CallCmd::FinishMemo).await;
    encoded(client).await;
    client
        .seen
        .iter()
        .rev()
        .find_map(|u| match u {
            CallUpdate::Memo { data, .. } => Some(data.clone()),
            _ => None,
        })
        .expect("a memo")
}

/// Pulls samples until playback ends; whether anything audible came out.
async fn play_out(client: &mut Client) -> bool {
    let mut audible = false;
    let mut out = [0i16; 1920];
    for _ in 0..200 {
        client.devices.listen(&mut out);
        audible |= out.iter().any(|&s| s != 0);
        settle().await;
        if !client.snapshot().playing_memo {
            break;
        }
    }
    audible
}

/// Decoding runs on a blocking thread.
async fn playing(client: &mut Client, data: std::sync::Arc<[u8]>) {
    client.send(CallCmd::PlayMemo(data)).await;
    for _ in 0..1000 {
        if client.devices.output().is_some() {
            break;
        }
        wait(10).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_memo_plays_through_the_chosen_output_until_it_ends() {
    let server = server();
    let mut chosen = settings(MicMode::VoiceActivity);
    chosen.voice.output = "fake-speakers".into();
    let mut me = Client::with(
        &server,
        Setup {
            settings: chosen,
            ..Setup::default()
        },
    )
    .await;
    let data = a_recording(&mut me).await;
    assert_eq!(me.devices.output(), None);
    playing(&mut me, data.clone()).await;
    assert!(me.snapshot().playing_memo);
    assert_eq!(me.devices.output().as_deref(), Some("fake-speakers"));
    assert!(me.calls.has_active_timer());
    assert!(play_out(&mut me).await);
    assert!(!me.snapshot().playing_memo);
    assert_eq!(me.devices.output(), None);
    assert!(!me.calls.has_active_timer());

    // Stopped, and replaced by a new one.
    playing(&mut me, data.clone()).await;
    me.send(CallCmd::StopMemo).await;
    assert!(!me.snapshot().playing_memo);
    assert_eq!(me.devices.output(), None);
    me.calls.command(CallCmd::PlayMemo(data.clone()));
    playing(&mut me, data).await;
    assert!(me.snapshot().playing_memo);
    assert!(play_out(&mut me).await);
    assert!(me.failures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn memo_playback_gives_way_and_reports_failures() {
    let server = server();
    let mut me = Client::new(&server).await;
    let data = a_recording(&mut me).await;

    playing(&mut me, data.clone()).await;
    me.join(guild_room(ROOM)).await;
    assert!(!me.snapshot().playing_memo);
    me.send(CallCmd::PlayMemo(data.clone())).await;
    assert_eq!(me.failures(), ["Leave voice before playing a memo."]);
    me.send(CallCmd::Leave).await;

    playing(&mut me, data.clone()).await;
    me.send(CallCmd::RecordMemo).await;
    assert!(!me.snapshot().playing_memo);
    me.send(CallCmd::PlayMemo(data.clone())).await;
    assert_eq!(me.failures()[1], "Finish or cancel the voice memo first.");
    me.send(CallCmd::CancelMemo).await;

    let failed = "Could not play this recording. Check the audio and output device.";
    playing(&mut me, data.clone()).await;
    me.devices.disconnect();
    settle().await;
    assert!(!me.snapshot().playing_memo);
    assert_eq!(me.failures()[2], failed);

    me.send(CallCmd::PlayMemo(vec![0u8; 100].into())).await;
    wait(100).await;
    assert!(!me.snapshot().playing_memo);
    assert_eq!(me.failures()[3], failed);
    assert_eq!(me.devices.output(), None);

    playing(&mut me, data).await;
    me.calls.shutdown().await;
    assert_eq!(me.devices.output(), None);
}

#[tokio::test(start_paused = true)]
async fn passive_update_v2_preserves_and_updates_members_with_empty_voice_states() {
    let server = server();
    let mut me = Client::new(&server).await;
    const OTHER: &str = "100000000000000003";
    const THIRD: &str = "100000000000000004";

    me.gateway(
        "PASSIVE_UPDATE_V2",
        json!({
            "guild_id": GUILD,
            "updated_voice_states": [
                { "user_id": PEER, "channel_id": ROOM },
                { "user_id": OTHER, "channel_id": ROOM }
            ],
        }),
    )
    .await;
    // Empty `voice_states` alongside delta arrays must not remove PEER.
    me.gateway(
        "PASSIVE_UPDATE_V2",
        json!({
            "guild_id": GUILD,
            "voice_states": [],
            "updated_voice_states": [
                { "user_id": THIRD, "channel_id": ROOM, "self_mute": true }
            ],
            "removed_voice_states": [
                { "user_id": OTHER }
            ],
        }),
    )
    .await;

    me.join(guild_room(ROOM)).await;
    wait(100).await;
    let call = me.call().unwrap();
    let ids: Vec<&str> = call.participants.iter().map(|p| &*p.id).collect();
    assert!(ids.contains(&ME), "{ids:?}");
    assert!(ids.contains(&PEER), "PEER preserved: {ids:?}");
    assert!(ids.contains(&THIRD), "THIRD added: {ids:?}");
    assert!(
        !ids.contains(&OTHER),
        "OTHER removed via object user_id: {ids:?}"
    );
}
