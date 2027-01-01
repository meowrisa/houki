//! Go Live: publishing, watching, the local preview, the source picker and every way
//! they end. The screen and codecs are fakes; the stream server is in this process.

use crate::media::source;
use crate::server::{Server, lock};
use crate::support::*;
use aaacord_net::{Error, Rejection};
use aaacord_session::calls::StreamRequest;
use aaacord_session::calls::contract::{
    CallCmd, CallUpdate, MAX_WATCHED, Phase, StreamPhase, StreamState,
};
use aaacord_session::transport::TransportGuard;
use aaacord_state::settings::ShareOptions;
use aaacord_types::Access;
use aaacord_voice::stream::STREAM_JOIN_TIMEOUT;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

const MY_KEY: &str = "guild:100:12345:101";
const PEER_KEY: &str = "guild:100:12345:102";
const THIRD: &str = "103";

fn quality() -> ShareOptions {
    ShareOptions::live(720, true, 30)
}

fn go_live(handle: isize, sound: bool) -> CallCmd {
    CallCmd::GoLive {
        source: source(handle),
        options: quality(),
        sound,
    }
}

fn preview(handle: isize) -> CallCmd {
    CallCmd::Preview {
        source: source(handle),
        options: quality(),
    }
}

fn watch(owner: &str) -> CallCmd {
    CallCmd::Watch {
        owner: owner.into(),
    }
}

fn sharing(client: &mut Client) -> Option<StreamState> {
    client.snapshot().sharing.clone()
}

fn watching(client: &mut Client) -> Option<StreamState> {
    client.snapshot().watching.first().cloned()
}

/// Whose streams are watched, oldest first.
fn watched(client: &mut Client) -> Vec<String> {
    let snapshot = client.snapshot();
    let owners = snapshot.watching.iter().map(|w| w.owner.to_string());
    owners.collect()
}

fn stop_watching(owner: Option<&str>) -> CallCmd {
    CallCmd::StopWatching {
        owner: owner.map(Into::into),
    }
}

fn volume(owner: &str, percent: i32) -> CallCmd {
    CallCmd::StreamVolume {
        owner: owner.into(),
        percent,
    }
}

fn sharing_phase(client: &mut Client) -> Option<StreamPhase> {
    sharing(client).map(|s| s.phase)
}

fn watching_phase(client: &mut Client) -> Option<StreamPhase> {
    watching(client).map(|s| s.phase)
}

/// The colour of every picture received so far.
fn pictures(client: &mut Client, watched: bool) -> Vec<u8> {
    client.drain();
    client
        .seen
        .iter()
        .filter_map(|u| match u {
            CallUpdate::WatchedPicture { picture: p, .. } if watched => Some(p.bgra()[0]),
            CallUpdate::SharedPicture(p) if !watched => Some(p.bgra()[0]),
            _ => None,
        })
        .collect()
}

fn deletes(client: &Client) -> usize {
    client
        .signal
        .streams()
        .iter()
        .filter(|r| matches!(r, StreamRequest::Delete { .. }))
        .count()
}

/// The participant's voice state says whether they are sharing.
fn streams_now(client: &Client, user: &str, on: bool) {
    client.signal.dispatch(
        "VOICE_STATE_UPDATE",
        json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": user, "self_stream": on }),
    );
}

fn access(stream: bool, speak: bool) -> Access {
    Access {
        join: true,
        speak,
        stream,
        ..Access::NONE
    }
}

fn stream_server(server: &Server) -> Server {
    lock(server).streams.clone().unwrap()
}

/// Alone in a voice channel.
async fn joined(server: &Server) -> Client {
    let mut me = Client::new(server).await;
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    assert_eq!(me.phase(), Some(Phase::WaitingForPeers));
    me
}

/// Nothing of a stream is left: no capture, no second connection.
fn assert_stopped(me: &mut Client) {
    assert_eq!(me.screen.open(), 0);
    assert_eq!(me.screen.sound_open(), 0);
    assert_eq!(sharing(me), None);
    assert_eq!(me.snapshot().previewing, None);
    // The call's own socket, if any.
    assert!(me.sockets.open.load(Ordering::SeqCst) <= 1);
}

/// Two engines; `me` shares a still picture and `peer` watches it.
async fn on_air(server: &Server, sound: bool) -> (Client, Client) {
    on_air_with(server, sound, Setup::default()).await
}

async fn on_air_with(server: &Server, sound: bool, setup: Setup) -> (Client, Client) {
    let (mut me, mut peer) = pair(server, setup).await;
    me.send(go_live(1, sound)).await;
    me.screen.until("capture starts", |s| s.open() == 1).await;
    // A still window draws once.
    me.screen.show(40);
    me.until("connected", |c| sharing_phase(c) == Some(StreamPhase::Live))
        .await;
    assert_eq!(watching(&mut peer), None, "nothing is watched unasked");
    streams_now(&peer, ME, true);
    wait(10).await;
    peer.send(watch(ME)).await;
    peer.until("first picture", |c| {
        watching_phase(c) == Some(StreamPhase::Live) && !pictures(c, true).is_empty()
    })
    .await;
    (me, peer)
}

#[tokio::test]
async fn one_engine_publishes_and_the_other_watches() {
    let server = server();
    let (mut me, mut peer) = on_air(&server, false).await;
    assert_eq!(pictures(&mut peer, true)[0], 40);
    assert_eq!(pictures(&mut me, false), [40]);
    let mine = sharing(&mut me).unwrap();
    assert_eq!(&*mine.owner, ME);
    assert_eq!(mine.source, Some(source(1)));
    assert!(!mine.sound);
    me.until("size", |c| sharing(c).unwrap().size == Some((64, 36)))
        .await;
    let theirs = watching(&mut peer).unwrap();
    assert_eq!(&*theirs.owner, ME);
    assert_eq!(theirs.source, None);
    peer.until("size", |c| watching(c).unwrap().size == Some((64, 36)))
        .await;
    assert_eq!(
        me.signal.streams(),
        [
            StreamRequest::Create {
                guild: Some(GUILD.into()),
                channel: ROOM.into()
            },
            StreamRequest::SetPaused {
                key: MY_KEY.into(),
                paused: false
            },
        ]
    );
    assert_eq!(
        peer.signal.streams(),
        [StreamRequest::Watch { key: MY_KEY.into() }]
    );

    me.signal.dispatch(
        "STREAM_UPDATE",
        json!({ "stream_key": MY_KEY, "viewer_ids": [PEER], "paused": false }),
    );
    me.until("viewers", |c| sharing(c).unwrap().viewers == [PEER.into()])
        .await;

    // Pause: nothing captured meanwhile is ever shown.
    me.send(CallCmd::PauseStream(true)).await;
    assert_eq!(sharing_phase(&mut me), Some(StreamPhase::Paused));
    peer.signal.dispatch(
        "STREAM_UPDATE",
        json!({ "stream_key": MY_KEY, "paused": true }),
    );
    peer.until("paused", |c| watching_phase(c) == Some(StreamPhase::Paused))
        .await;
    me.screen.show(90);
    wait(200).await;
    me.send(CallCmd::PauseStream(false)).await;
    me.until("resumed", |c| sharing_phase(c) == Some(StreamPhase::Live))
        .await;
    peer.signal.dispatch(
        "STREAM_UPDATE",
        json!({ "stream_key": MY_KEY, "paused": false }),
    );
    peer.until("resumed", |c| watching_phase(c) == Some(StreamPhase::Live))
        .await;
    me.screen.show(120);
    peer.until("pictures again", |c| pictures(c, true).contains(&120))
        .await;
    assert!(!pictures(&mut peer, true).contains(&90));
    assert!(!pictures(&mut me, false).contains(&90));
    let paused: Vec<bool> = me
        .signal
        .streams()
        .iter()
        .filter_map(|r| match r {
            StreamRequest::SetPaused { paused, .. } => Some(*paused),
            _ => None,
        })
        .collect();
    assert_eq!(paused, [false, true, false]);

    me.send(CallCmd::StopStream).await;
    me.screen.until("capture closes", |s| s.open() == 0).await;
    assert_stopped(&mut me);
    assert_eq!(deletes(&me), 1);
    peer.until("ended", |c| watching(c).is_none()).await;
    assert_eq!(peer.failures(), ["Stream ended."]);
    assert_eq!(me.failures(), Vec::<String>::new());
    assert_eq!(peer.phase(), Some(Phase::Ready), "the call carries on");
}

/// GStreamer on both ends, not the fakes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_stream_is_watched_through_the_real_codecs() {
    let setup = Setup {
        codecs: std::sync::Arc::new(aaacord_video::SystemCodecs),
        ..Setup::default()
    };
    let server = server();
    let (mut me, mut peer) = on_air_with(&server, false, setup).await;
    let near = |c: &mut Client, colour: u8| {
        pictures(c, true)
            .last()
            .is_some_and(|seen| seen.abs_diff(colour) <= 6)
    };
    assert!(near(&mut peer, 40));
    me.screen.show(200);
    peer.until("the next picture", |c| near(c, 200)).await;
    peer.until("size", |c| watching(c).unwrap().size == Some((64, 36)))
        .await;
    assert_eq!(me.failures(), Vec::<String>::new());
    assert_eq!(peer.failures(), Vec::<String>::new());
}

#[tokio::test]
async fn stream_sound_is_announced_again_after_a_server_mute_is_lifted() {
    let server = server();
    let streams = stream_server(&server);
    let (mut me, mut peer) = on_air(&server, true).await;
    me.screen.until("sound", |s| s.sound_open() == 1).await;
    me.until("sound flows", |c| sharing(c).unwrap().sound).await;
    assert_eq!(lock(&streams).speaking(ME), Some(2));

    // The viewer hears it in the call's output.
    let mut out = [0i16; 1920];
    for _ in 0..200 {
        me.screen.sound();
        wait(20).await;
        peer.devices.listen(&mut out);
        if watching(&mut peer).unwrap().sound {
            break;
        }
    }
    assert!(watching(&mut peer).unwrap().sound);
    peer.send(volume(ME, 0)).await;
    assert!(!watching(&mut peer).unwrap().sound);
    peer.send(volume(ME, 500)).await;
    assert!(watching(&mut peer).unwrap().sound);

    let moderate = |mute| {
        me.signal
            .own_state(Some(GUILD), Some(ROOM), json!({ "mute": mute }));
    };
    moderate(true);
    me.screen
        .until("sound capture stops", |s| s.sound_open() == 0)
        .await;
    me.until("silent", |c| !sharing(c).unwrap().sound).await;
    wait(100).await;
    assert_eq!(lock(&streams).speaking(ME), Some(0));

    me.signal
        .own_state(Some(GUILD), Some(ROOM), json!({ "mute": false }));
    me.screen
        .until("sound capture restarts", |s| s.sound_open() == 1)
        .await;
    me.until("sound again", |c| sharing(c).unwrap().sound).await;
    wait(100).await;
    assert_eq!(lock(&streams).speaking(ME), Some(2));

    // Capture that dies by itself stays off for this share.
    let started = me.screen.state(|s| s.sound_started);
    me.screen.end_sound();
    me.until("sound lost", |c| !sharing(c).unwrap().sound).await;
    for mute in [true, false] {
        me.signal
            .own_state(Some(GUILD), Some(ROOM), json!({ "mute": mute }));
        wait(100).await;
    }
    assert_eq!(me.screen.state(|s| s.sound_started), started);
    assert_eq!(sharing_phase(&mut me), Some(StreamPhase::Live));

    me.send(CallCmd::PauseStream(true)).await;
    me.screen
        .until("paused sound stops", |s| s.sound_open() == 0)
        .await;
    me.send(CallCmd::StopStream).await;
    me.screen.until("all stopped", |s| s.open() == 0).await;
    assert_eq!(me.screen.sound_open(), 0);
}

#[tokio::test]
async fn failed_stream_sound_is_not_retried_and_the_pictures_carry_on() {
    let server = server();
    let (mut me, mut peer) = pair(&server, Setup::default()).await;
    me.screen.state(|s| s.refuse_sound = true);
    me.send(go_live(1, true)).await;
    me.screen.until("capture", |s| s.open() == 1).await;
    me.screen.show(40);
    me.until("live", |c| sharing_phase(c) == Some(StreamPhase::Live))
        .await;
    streams_now(&peer, ME, true);
    wait(10).await;
    peer.send(watch(ME)).await;
    peer.until("picture", |c| !pictures(c, true).is_empty())
        .await;
    me.screen
        .until("sound asked", |s| s.state(|s| s.sound_started) == 1)
        .await;
    for mute in [true, false] {
        me.signal
            .own_state(Some(GUILD), Some(ROOM), json!({ "mute": mute }));
        wait(100).await;
    }
    assert_eq!(me.screen.state(|s| s.sound_started), 1);
    let mine = sharing(&mut me).unwrap();
    assert_eq!((mine.sound, mine.phase), (false, StreamPhase::Live));
    assert!(me.failures().is_empty());
}

#[tokio::test]
async fn shutting_down_stops_capture_sound_and_the_stream() {
    let server = server();
    let streams = stream_server(&server);
    let (me, _peer) = on_air(&server, true).await;
    me.screen.until("sound", |s| s.sound_open() == 1).await;
    me.calls.shutdown().await;
    assert_eq!(me.screen.open(), 0);
    assert_eq!(me.screen.sound_open(), 0);
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    wait(20).await;
    assert!(!lock(&streams).users().contains(&ME.to_owned()));
    assert!(!me.calls.has_active_timer());
    assert_eq!(deletes(&me), 0, "leaving voice ends it on the server");
}

#[tokio::test]
async fn a_dropped_handle_or_engine_stops_capture() {
    let server = server();
    let (me, _peer) = on_air(&server, true).await;
    me.screen.until("sound", |s| s.sound_open() == 1).await;
    let screen = me.screen.clone();
    let Client { calls, task, .. } = me;
    drop(calls);
    task.await.unwrap();
    assert_eq!((screen.open(), screen.sound_open()), (0, 0));

    // The whole engine task going away.
    let server = crate::support::server();
    let me = joined(&server).await;
    let mut me = me;
    me.send(preview(1)).await;
    assert_eq!(me.screen.open(), 1);
    let screen = me.screen.clone();
    me.task.abort();
    let _ = me.task.await;
    assert_eq!(screen.open(), 0);
}

#[tokio::test]
async fn an_owner_who_stops_sharing_ends_the_watch() {
    let server = server();
    let (me, mut peer) = on_air(&server, false).await;
    streams_now(&peer, ME, false);
    peer.until("ended", |c| watching(c).is_none()).await;
    assert_eq!(peer.failures(), ["Stream ended."]);
    wait(20).await;
    assert_eq!(deletes(&peer), 1);
    drop(me);
}

#[tokio::test(start_paused = true)]
async fn a_closed_source_ends_the_share() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(go_live(1, false)).await;
    assert_eq!(sharing_phase(&mut me), Some(StreamPhase::Live));
    assert!(me.calls.has_active_timer());
    me.screen.end("The shared window closed.");
    settle().await;
    assert_stopped(&mut me);
    assert_eq!(me.failures(), ["The shared window closed."]);
    assert_eq!(deletes(&me), 1);
    assert_eq!(me.phase(), Some(Phase::WaitingForPeers));
}

#[tokio::test(start_paused = true)]
async fn a_source_that_cannot_be_captured_announces_nothing() {
    let server = server();
    let mut me = joined(&server).await;
    me.screen.state(|s| s.refuse = Some("No such window."));
    for command in [go_live(1, true), preview(1)] {
        me.send(command).await;
        assert_stopped(&mut me);
    }
    assert_eq!(me.failures(), ["No such window."; 2]);
    assert!(me.signal.streams().is_empty());
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_call_that_ends_while_capture_starts_leaves_nothing_behind() {
    let server = server();
    for command in [go_live(1, true), preview(1)] {
        let mut me = joined(&server).await;
        me.screen.hold();
        me.send(command).await;
        me.screen.until("starting", |s| s.waiting() == 1).await;
        me.send(CallCmd::Leave).await;
        assert_eq!(sharing(&mut me), None);
        assert_eq!(me.snapshot().previewing, None);
        me.screen.release();
        me.screen
            .until("the late capture closes", |s| {
                s.state(|s| s.started.len() == 1) && s.open() == 0 && s.waiting() == 0
            })
            .await;
        wait(50).await;
        assert_eq!(me.screen.open(), 0);
        assert!(me.signal.streams().is_empty());
        assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 1);
        assert!(me.failures().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_preview_stays_local_and_carries_into_its_share() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(preview(1)).await;
    assert_eq!(me.snapshot().previewing, Some(source(1)));
    me.screen.show(10);
    assert_eq!(pictures(&mut me, false), [10]);
    assert!(me.signal.streams().is_empty(), "nothing is sent");
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 1);

    me.send(go_live(1, false)).await;
    assert_eq!(me.screen.starts(), 1, "the same capture carries on");
    assert_eq!(me.snapshot().previewing, None);
    assert_eq!(sharing(&mut me).unwrap().source, Some(source(1)));
    me.screen.show(11);
    assert_eq!(pictures(&mut me, false), [10, 11]);

    for command in [preview(2), go_live(2, false)] {
        me.send(command).await;
    }
    assert_eq!(
        me.failures(),
        ["Stop sharing before choosing another source."; 2]
    );
    me.send(go_live(1, false)).await;
    assert_eq!(me.failures().len(), 2);
    assert_eq!(me.screen.starts(), 1);
    assert_eq!(me.screen.open(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_replaced_or_stopped_preview_shows_nothing_more() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(preview(1)).await;
    me.send(preview(2)).await;
    assert_eq!(me.screen.open(), 1);
    assert_eq!(me.snapshot().previewing, Some(source(2)));
    me.screen.show_late(99);
    assert!(pictures(&mut me, false).is_empty(), "stale source");
    me.send(preview(2)).await;
    assert_eq!(me.screen.starts(), 2, "not restarted");

    // Another source for the share: the preview goes.
    me.send(go_live(3, false)).await;
    assert_eq!(me.screen.starts(), 3);
    assert_eq!(me.screen.open(), 1);
    me.send(CallCmd::StopStream).await;
    assert_stopped(&mut me);

    me.send(preview(1)).await;
    me.send(CallCmd::StopPreview).await;
    assert_stopped(&mut me);
    me.send(preview(1)).await;
    me.screen.end("The shared window closed.");
    settle().await;
    assert_stopped(&mut me);
    assert_eq!(me.failures(), ["The shared window closed."]);
    me.send(preview(1)).await;
    me.send(CallCmd::Leave).await;
    assert_stopped(&mut me);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_announced_while_the_system_chooser_is_open() {
    let server = server();
    let mut me = joined(&server).await;
    me.screen.state(|s| s.choosing = true);
    me.send(preview(1)).await;
    me.send(go_live(1, false)).await;
    settle().await;
    assert_eq!(me.screen.starts(), 1);
    assert!(me.signal.streams().is_empty(), "still choosing");
    assert_eq!(sharing_phase(&mut me), Some(StreamPhase::Starting));
    me.screen.choose();
    me.until("announced", |c| !c.signal.streams().is_empty())
        .await;
    me.send(CallCmd::StopStream).await;

    // Given up on: the capture goes and nothing was said.
    let said = me.signal.streams().len();
    me.send(go_live(1, false)).await;
    settle().await;
    me.send(CallCmd::StopStream).await;
    settle().await;
    assert_stopped(&mut me);
    me.screen.choose();
    settle().await;
    assert_eq!(me.signal.streams().len(), said);
    assert!(me.failures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_ui_gets_only_the_newest_picture() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(preview(1)).await;
    for colour in 1..=50 {
        me.screen.show(colour);
    }
    assert_eq!(pictures(&mut me, false), [50]);
}

#[tokio::test(start_paused = true)]
async fn the_answer_to_an_old_close_does_not_end_the_next_stream() {
    let server = server();
    let mut me = joined(&server).await;
    me.signal.mute_streams.store(true, Ordering::SeqCst);
    me.send(go_live(1, false)).await;
    me.send(CallCmd::StopStream).await;
    assert_eq!(deletes(&me), 1);
    me.send(go_live(1, false)).await;
    let delete = json!({ "stream_key": MY_KEY, "reason": "user_requested" });
    me.signal.dispatch("STREAM_DELETE", delete.clone());
    settle().await;
    assert!(sharing(&mut me).is_some(), "stale");
    me.signal.open_stream(MY_KEY);
    settle().await;
    assert_eq!(sharing_phase(&mut me), Some(StreamPhase::Live));
    me.signal.dispatch("STREAM_DELETE", delete);
    settle().await;
    assert_stopped(&mut me);
    assert_eq!(me.failures(), ["Stream ended."]);
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_stream_times_out() {
    let server = server();
    let mut me = joined(&server).await;
    me.signal.mute_streams.store(true, Ordering::SeqCst);
    me.send(go_live(1, false)).await;
    wait(14_000).await;
    assert_eq!(sharing_phase(&mut me), Some(StreamPhase::Starting));
    assert!(me.calls.has_active_timer());
    wait(2_000).await;
    assert_stopped(&mut me);
    assert_eq!(me.failures(), ["Stream connection timed out."]);
    assert_eq!(deletes(&me), 1);
    assert!(!me.calls.has_active_timer());
    // The call still reports its latency once.
    wait(600_000).await;
    me.drain();
    let seen = me.seen.len();
    wait(600_000).await;
    me.drain();
    assert_eq!(me.seen.len(), seen, "idle is silent");
    assert_eq!(me.signal.streams().len(), 2, "no retry");
}

#[tokio::test(start_paused = true)]
async fn a_refused_stream_says_why_and_is_not_retried() {
    let server = server();
    let mut me = joined(&server).await;
    me.signal.mute_streams.store(true, Ordering::SeqCst);
    streams_now(&me, PEER, true);
    for (command, key, reason) in [
        (watch(PEER), PEER_KEY, "stream_full"),
        (go_live(1, false), MY_KEY, "unauthorized"),
    ] {
        me.send(command).await;
        me.signal.dispatch(
            "STREAM_DELETE",
            json!({ "stream_key": key, "reason": reason }),
        );
        wait(30_000).await;
        assert_stopped(&mut me);
        assert_eq!(watching(&mut me), None);
    }
    assert_eq!(
        me.failures(),
        [
            "This stream is full.",
            "You don\u{2019}t have permission to use this stream."
        ]
    );
    assert_eq!(deletes(&me), 0);
    assert_eq!(me.signal.streams().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_request_that_fails_ends_the_stream() {
    let server = server();
    let mut me = joined(&server).await;
    *lock(&me.signal.refuse_stream) = Some(Error::NotConnected);
    me.send(go_live(1, false)).await;
    assert_stopped(&mut me);
    assert_eq!(me.failures(), ["Couldn’t open this stream."]);

    *lock(&me.signal.refuse_stream) = None;
    me.send(go_live(1, false)).await;
    *lock(&me.signal.refuse_stream) = Some(Error::NotConnected);
    me.send(CallCmd::PauseStream(true)).await;
    assert_stopped(&mut me);
    assert_eq!(
        me.failures()[1],
        "Couldn’t update the stream. Sharing stopped."
    );

    // A rejected session ends the call with it.
    *lock(&me.signal.refuse_stream) = Some(Error::SessionRejected(Rejection::Verification));
    me.send(go_live(1, false)).await;
    assert_stopped(&mut me);
    assert_eq!(me.phase(), None);
}

#[tokio::test(start_paused = true)]
async fn watching_needs_a_call_and_someone_sharing() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.send(watch(PEER)).await;
    assert_eq!(me.failures(), ["Join this voice channel to watch."]);
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    me.send(watch(PEER)).await;
    assert_eq!(me.failures()[1], "Stream ended.");
    me.signal
        .own_state(Some(GUILD), Some(ROOM), json!({ "self_stream": true }));
    me.send(watch(ME)).await;
    assert!(me.signal.streams().is_empty());

    streams_now(&me, PEER, true);
    streams_now(&me, THIRD, true);
    me.send(watch(PEER)).await;
    me.send(watch(PEER)).await;
    assert_eq!(me.signal.streams().len(), 1);
    assert_eq!(&*watching(&mut me).unwrap().owner, PEER);
    me.send(watch(THIRD)).await;
    assert_eq!(watched(&mut me), [PEER, THIRD]);
    assert_eq!(deletes(&me), 0, "the first one carries on");
    me.send(stop_watching(None)).await;
    assert!(watched(&mut me).is_empty());
    assert_eq!(deletes(&me), 2);
    me.send(volume(PEER, 10)).await;
    assert_eq!(me.failures().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn streams_watched_together_end_one_by_one() {
    let server = server();
    let mut me = joined(&server).await;
    // The stream server never answers, so only the bookkeeping is seen.
    me.signal.mute_streams.store(true, Ordering::SeqCst);
    let owners: Vec<String> = (0..=MAX_WATCHED).map(|n| (201 + n).to_string()).collect();
    for owner in &owners {
        streams_now(&me, owner, true);
        me.send(watch(owner)).await;
    }
    assert_eq!(watched(&mut me), owners[..MAX_WATCHED]);
    assert_eq!(
        me.failures(),
        ["You can watch 4 streams at once. Stop one first."]
    );
    assert_eq!(me.signal.streams().len(), MAX_WATCHED);

    // Stopped by us.
    me.send(stop_watching(Some(&owners[1]))).await;
    assert_eq!(watched(&mut me), [&*owners[0], &owners[2], &owners[3]]);
    assert_eq!(deletes(&me), 1);
    me.send(stop_watching(Some(&owners[1]))).await;
    assert_eq!(deletes(&me), 1, "not stopped twice");
    // Refused by the server.
    me.signal.dispatch(
        "STREAM_DELETE",
        json!({ "stream_key": format!("guild:{GUILD}:{ROOM}:{}", owners[2]), "reason": "stream_full" }),
    );
    settle().await;
    assert_eq!(watched(&mut me), [&*owners[0], &owners[3]]);
    // Ended by its owner.
    streams_now(&me, &owners[0], false);
    settle().await;
    assert_eq!(watched(&mut me), [&*owners[3]]);
    assert_eq!(
        me.failures()[1..],
        ["This stream is full.", "Stream ended."]
    );
    // There is room again.
    me.send(watch(&owners[4])).await;
    assert_eq!(watched(&mut me), [&*owners[3], &owners[4]]);
    // One that never connects goes alone.
    wait(1_000).await;
    me.send(watch(&owners[1])).await;
    let limit = u64::try_from(STREAM_JOIN_TIMEOUT.as_millis()).unwrap();
    wait(limit - 500).await;
    assert_eq!(watched(&mut me), [&*owners[1]]);

    let before = deletes(&me);
    me.send(CallCmd::Leave).await;
    assert!(watched(&mut me).is_empty(), "nothing outlives the call");
    assert_eq!(deletes(&me), before);
    wait(60_000).await;
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn losing_permission_stops_the_share() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(go_live(1, false)).await;
    me.calls.access(ROOM.into(), Some(access(false, true)));
    settle().await;
    assert_stopped(&mut me);
    assert_eq!(me.failures(), ["Screen sharing permission removed."]);
    assert!(me.call().is_some(), "the call carries on");
    for command in [go_live(1, false), preview(1)] {
        me.send(command).await;
        assert_stopped(&mut me);
    }
    assert_eq!(me.failures()[1..], ["You can’t share in this channel."; 2]);

    me.calls.access(ROOM.into(), Some(access(true, true)));
    me.send(go_live(1, false)).await;
    assert!(sharing(&mut me).is_some());
    me.calls.access(ROOM.into(), Some(access(true, false)));
    settle().await;
    assert_eq!(me.phase(), None);
    assert_stopped(&mut me);
}

#[tokio::test(start_paused = true)]
async fn a_stream_never_outlives_its_account_or_gateway() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(go_live(1, false)).await;
    me.gateway("READY", ready_payload("999")).await;
    assert_stopped(&mut me);
    assert_eq!(deletes(&me), 0);

    let server = crate::support::server();
    let mut me = joined(&server).await;
    me.send(go_live(1, false)).await;
    me.signal.hook().disconnected(SystemTime::now());
    settle().await;
    assert!(sharing(&mut me).is_some(), "a gap alone keeps it");
    me.signal.hook().closed();
    settle().await;
    assert_stopped(&mut me);
    assert_eq!(deletes(&me), 0);
}

#[tokio::test(start_paused = true)]
async fn a_share_survives_a_resume_and_a_stop_made_meanwhile_is_sent() {
    let server = server();
    let mut me = joined(&server).await;
    me.send(go_live(1, false)).await;
    me.signal.hook().disconnected(SystemTime::now());
    settle().await;
    me.gateway("RECONNECTING", json!({})).await;
    me.gateway("RESUMED", json!({})).await;
    assert!(sharing(&mut me).is_some());

    me.signal.hook().disconnected(SystemTime::now());
    settle().await;
    me.send(CallCmd::StopStream).await;
    assert!(sharing(&mut me).is_none());
    assert_eq!(deletes(&me), 0);
    me.gateway("RESUMED", json!({})).await;
    assert_eq!(deletes(&me), 1);
}

#[tokio::test(start_paused = true)]
async fn a_share_ends_when_the_voice_session_is_replaced() {
    for new_session in [true, false] {
        let server = crate::support::server();
        let mut me = joined(&server).await;
        me.send(go_live(1, false)).await;
        if new_session {
            me.signal.hook().disconnected(SystemTime::now());
            settle().await;
            me.signal.renew_session();
            me.gateway("READY", ready_payload(ME)).await;
        } else {
            me.signal
                .move_server(GUILD, json!("moved.discord.media"), "second");
        }
        wait(1000).await;
        assert!(me.call().is_some(), "{:?}", me.failures());
        assert!(sharing(&mut me).is_none(), "{new_session}");
        assert_eq!(me.failures(), ["Stream ended."]);
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_that_needs_the_network_is_built_offline() {
    let server = server();
    let mut me = Client::with(
        &server,
        Setup {
            guard: Some(TransportGuard::offline()),
            ..Setup::default()
        },
    )
    .await;
    me.join(guild_room(ROOM)).await;
    let refused = me.failures()[0].clone();
    let attempts = me.guard.refused_attempts();
    for command in [go_live(1, true), watch(PEER)] {
        me.send(command).await;
    }
    assert_eq!(me.failures()[1..], [refused.clone(), refused]);
    assert_eq!(me.guard.refused_attempts(), attempts + 2);
    me.send(preview(1)).await;
    assert_eq!(me.failures()[3], "Join a voice channel to go live.");
    assert_eq!(me.screen.starts(), 0);
    assert!(me.signal.log().is_empty());
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 0);

    // The picker is local.
    me.send(CallCmd::ListSources).await;
    me.send(CallCmd::Thumbnail {
        source: source(1),
        max: (320, 180),
    })
    .await;
    me.drain();
    assert!(
        me.seen
            .iter()
            .any(|u| matches!(u, CallUpdate::Sources(s) if s.len() == 2))
    );
    assert!(me.seen.iter().any(|u| matches!(
        u,
        CallUpdate::Thumbnail {
            picture: Some(_),
            ..
        }
    )));
    assert!(!me.calls.has_active_timer());
}

fn thumbnails(client: &mut Client) -> Vec<isize> {
    client.drain();
    client
        .seen
        .iter()
        .filter_map(|u| match u {
            CallUpdate::Thumbnail { source, .. } => Some(source.handle),
            _ => None,
        })
        .collect()
}

fn thumbnail(handle: isize) -> CallCmd {
    CallCmd::Thumbnail {
        source: source(handle),
        max: (320, 180),
    }
}

#[tokio::test]
async fn thumbnails_run_two_at_a_time() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.screen.hold();
    for handle in 1..=6 {
        me.calls.command(thumbnail(handle));
    }
    me.screen.until("two running", |s| s.waiting() == 2).await;
    wait(50).await;
    assert_eq!(me.screen.waiting(), 2);
    me.screen.release();
    me.until("all drawn", |c| thumbnails(c).len() == 6).await;
    assert_eq!(me.screen.state(|s| s.most_thumbnailing), 2);
}

#[tokio::test]
async fn thumbnails_of_an_older_list_are_dropped() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.screen.hold();
    for handle in 1..=4 {
        me.calls.command(thumbnail(handle));
    }
    me.screen.until("two running", |s| s.waiting() == 2).await;
    me.calls.command(CallCmd::ListSources);
    me.calls.command(thumbnail(9));
    wait(50).await;
    me.screen.release();
    me.until("the new one", |c| thumbnails(c).contains(&9))
        .await;
    wait(50).await;
    assert_eq!(thumbnails(&mut me), [9]);
    assert_eq!(
        me.screen.state(|s| s.thumbnails),
        3,
        "the queue was cleared"
    );
}
