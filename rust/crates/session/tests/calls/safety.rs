//! The rules that keep the microphone closed and the call from doing anything unasked.

use crate::server::lock;
use crate::support::*;
use aaacord_net::{Error, Rejection};
use aaacord_session::calls::contract::{CallCmd, CallTarget, Phase, StartOptions};
use aaacord_session::transport::TransportGuard;
use aaacord_voice::audio::MicMode;
use aaacord_voice::cues::Cue;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

fn leaves(client: &Client) -> usize {
    client
        .signal
        .states()
        .iter()
        .filter(|s| s.channel.is_none())
        .count()
}

/// No ring, ever, for anything but an outgoing private call into an empty room.
#[tokio::test(start_paused = true)]
async fn only_an_outgoing_private_call_rings_and_only_once() {
    let server = server();
    let mut me = Client::new(&server).await;

    me.join(guild_room(ROOM)).await;
    wait(100).await;
    assert_eq!(me.phase(), Some(Phase::WaitingForPeers));
    assert_eq!(me.signal.rings(), 0);
    me.send(CallCmd::Leave).await;

    me.join(CallTarget::Local).await;
    assert_eq!(me.signal.rings(), 0);
    me.send(CallCmd::Leave).await;

    // Joining a call someone else started does not ring.
    me.gateway(
        "CALL_CREATE",
        json!({ "channel_id": DM, "voice_states": [{ "user_id": PEER }], "ringing": [ME] }),
    )
    .await;
    assert_eq!(me.snapshot().incoming.as_deref(), Some(DM));
    me.send(CallCmd::Answer {
        channel: DM.into(),
        options: options(),
    })
    .await;
    wait(100).await;
    assert!(me.call().is_some());
    assert_eq!(me.signal.rings(), 0);
    me.send(CallCmd::Leave).await;
    me.gateway("CALL_DELETE", json!({ "channel_id": DM })).await;

    // Calling an empty DM rings once, after voice connects.
    me.join(dm()).await;
    wait(10_000).await;
    assert_eq!(me.signal.rings(), 1);
    assert!(me.call().unwrap().ringing_out);

    // Neither a voice resume nor a repeat of the command rings again.
    lock(&server).interrupt(ME);
    wait(1000).await;
    me.join(dm()).await;
    wait(100).await;
    assert_eq!(me.signal.rings(), 1);
    // Nobody answers: the ringing tone stops by itself.
    wait(31_000).await;
    assert!(!me.call().unwrap().ringing_out);
    assert_eq!(me.signal.rings(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_refused_ring_is_reported_and_not_retried() {
    let server = server();
    let mut me = Client::new(&server).await;
    *lock(&me.signal.refuse_ring) = Some(Error::Rejected {
        status: 403,
        code: None,
    });
    me.join(dm()).await;
    wait(20_000).await;
    assert_eq!(me.signal.rings(), 1);
    assert!(
        me.notices()
            .contains(&"Connected, but couldn’t ring the other participants.".into())
    );
    assert!(!me.call().unwrap().ringing_out);
}

#[tokio::test(start_paused = true)]
async fn the_microphone_stays_closed_until_the_encrypted_group_is_ready() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.join(guild_room(ROOM)).await;
    wait(5000).await;
    // Unmuted voice activity, connected, but alone: nothing may capture.
    assert_eq!(me.phase(), Some(Phase::WaitingForPeers));
    assert!(!me.muted());
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(me.devices.mic(), None);

    let mut peer = Client::with(
        &server,
        Setup {
            user: PEER,
            ..Setup::default()
        },
    )
    .await;
    peer.join(guild_room(ROOM)).await;
    wait(100).await;
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    assert_eq!(me.devices.captures(), 1);
    assert_eq!(peer.devices.captures(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_opens_nothing_and_times_out() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.signal.answer.store(false, Ordering::SeqCst);
    me.join(guild_room(ROOM)).await;
    wait(14_000).await;
    assert_eq!(me.phase(), Some(Phase::Joining));
    wait(2000).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(me.devices.output(), None);
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 0);
    assert_eq!(leaves(&me), 1);
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn losing_a_ready_call_never_reopens_the_microphone() {
    let server = server();
    let (mut me, mut peer) = pair(&server, Setup::default()).await;
    assert!(me.devices.mic().is_some());

    // The other participant leaves: not ready any more.
    peer.send(CallCmd::Leave).await;
    wait(100).await;
    assert!(me.muted(), "{:?}", me.call());
    assert_eq!(me.devices.mic(), None);
    let opened = me.devices.captures();

    peer.join(guild_room(ROOM)).await;
    wait(5000).await;
    assert!(me.muted());
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.captures(), opened);

    // Only the button brings it back.
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    me.send(CallCmd::Mute(false)).await;
    wait(100).await;
    assert!(me.devices.mic().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_voice_resume_never_reopens_the_microphone() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    lock(&server).interrupt(ME);
    wait(3000).await;
    assert_eq!(lock(&server).count(ME, 7), 1, "resumed, not re-identified");
    assert!(me.notices().contains(&"Reconnecting voice…".into()));
    assert!(me.muted());
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.captures(), 1);
}

#[tokio::test(start_paused = true)]
async fn without_auto_reconnect_a_dropped_voice_socket_ends_the_call() {
    let server = server();
    let mut prefs = settings(MicMode::VoiceActivity);
    prefs.auto_reconnect = false;
    let (mut me, _peer) = pair(
        &server,
        Setup {
            settings: prefs,
            ..Setup::default()
        },
    )
    .await;
    lock(&server).interrupt(ME);
    wait(3000).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.output(), None);
    assert_eq!(lock(&server).count(ME, 7), 0);
    assert!(!me.failures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_lifted_server_mute_never_reopens_the_microphone() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    me.signal
        .own_state(Some(GUILD), Some(ROOM), json!({ "mute": true }));
    wait(200).await;
    assert!(me.call().unwrap().server_muted);
    assert_eq!(me.devices.mic(), None);
    assert!(!me.call().unwrap().can_toggle_mic);
    // The button does nothing while the server mutes us.
    me.send(CallCmd::Mute(false)).await;
    assert_eq!(me.devices.mic(), None);

    me.signal
        .own_state(Some(GUILD), Some(ROOM), json!({ "mute": false }));
    wait(200).await;
    assert!(!me.call().unwrap().server_muted);
    assert!(me.muted());
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.captures(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_server_deafen_closes_the_speakers_and_microphone() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    assert!(me.devices.output().is_some());
    me.signal
        .own_state(Some(GUILD), Some(ROOM), json!({ "deaf": true }));
    wait(200).await;
    assert!(me.call().unwrap().server_deafened);
    assert_eq!(me.devices.output(), None);
    assert_eq!(me.devices.mic(), None);
    me.signal
        .own_state(Some(GUILD), Some(ROOM), json!({ "deaf": false }));
    wait(200).await;
    assert!(me.devices.output().is_some());
    assert_eq!(me.devices.mic(), None);
    assert!(me.muted());
}

#[tokio::test(start_paused = true)]
async fn changing_the_device_or_mode_mutes_but_sliders_do_not() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    let base = settings(MicMode::VoiceActivity).voice;

    let mut sliders = base.clone();
    sliders.gain = 150;
    sliders.volume = 50;
    sliders.threshold = 10;
    me.send(CallCmd::Options(sliders.clone())).await;
    assert!(!me.muted());
    assert!(me.devices.mic().is_some());

    for change in [
        |o: &mut aaacord_voice::audio::VoiceOptions| o.input = "fake-mic".into(),
        |o: &mut aaacord_voice::audio::VoiceOptions| o.mode = MicMode::Open,
        |o: &mut aaacord_voice::audio::VoiceOptions| o.background_ptt = true,
    ] {
        let mut next = sliders.clone();
        change(&mut next);
        me.send(CallCmd::Options(next)).await;
        assert!(me.muted());
        assert_eq!(me.devices.mic(), None);
        me.send(CallCmd::Mute(false)).await;
        assert!(me.devices.mic().is_some());
        me.send(CallCmd::Options(sliders.clone())).await;
        me.send(CallCmd::Mute(false)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn losing_permission_stops_the_call_and_the_audio() {
    use aaacord_types::Access;
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    let allowed = Access {
        join: true,
        speak: true,
        ..Access::NONE
    };
    // Another channel, and unchanged permissions, do nothing.
    me.calls.access(OTHER_ROOM.into(), None);
    me.calls.access(ROOM.into(), Some(allowed));
    settle().await;
    assert_eq!(me.phase(), Some(Phase::Ready));

    me.calls.access(
        ROOM.into(),
        Some(Access {
            speak: false,
            ..allowed
        }),
    );
    settle().await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.output(), None);
    assert_eq!(leaves(&me), 1);
    assert!(
        me.failures()
            .contains(&"Voice permissions changed. Audio stopped.".into())
    );

    me.join(guild_room(ROOM)).await;
    wait(100).await;
    me.calls.access(ROOM.into(), None);
    settle().await;
    assert_eq!(me.phase(), None);
    assert!(me.failures().contains(&"Voice channel unavailable.".into()));
}

#[tokio::test(start_paused = true)]
async fn a_channel_without_speak_permission_is_listen_only() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.send(CallCmd::Join {
        target: guild_room(ROOM),
        options: StartOptions {
            can_speak: false,
            ..options()
        },
    })
    .await;
    let mut peer = Client::with(
        &server,
        Setup {
            user: PEER,
            ..Setup::default()
        },
    )
    .await;
    peer.join(guild_room(ROOM)).await;
    wait(100).await;
    assert_eq!(me.phase(), Some(Phase::Ready));
    me.send(CallCmd::Mute(false)).await;
    assert_eq!(me.devices.captures(), 0);
    assert!(me.devices.output().is_some());
}

#[tokio::test(start_paused = true)]
async fn two_joins_raced_leave_exactly_one_call() {
    let server = server();
    let mut me = Client::new(&server).await;
    // Both queued before the engine sees either.
    me.calls.command(CallCmd::Join {
        target: guild_room(ROOM),
        options: options(),
    });
    me.calls.command(CallCmd::Join {
        target: guild_room(OTHER_ROOM),
        options: options(),
    });
    wait(1000).await;
    let call = me.call().expect("one call");
    assert_eq!(call.target, guild_room(OTHER_ROOM));
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 1);
    let states = me.signal.states();
    let sent: Vec<Option<&str>> = states.iter().map(|s| s.channel.as_deref()).collect();
    // The first is left before the second is joined.
    assert_eq!(&sent[..3], [Some(ROOM), None, Some(OTHER_ROOM)]);
    assert!(sent[3..].iter().all(|c| *c == Some(OTHER_ROOM)));

    // An answer never replaces a call.
    me.send(CallCmd::Answer {
        channel: DM.into(),
        options: options(),
    })
    .await;
    assert_eq!(me.call().unwrap().target, guild_room(OTHER_ROOM));
    assert_eq!(me.failures(), ["Leave the current call first."]);
}

#[tokio::test(start_paused = true)]
async fn leaving_during_the_connection_leaves_nothing_behind() {
    let server = server();
    let mut me = Client::new(&server).await;
    *lock(&me.sockets.dialing) = Dialing::Hang;
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 1);
    me.send(CallCmd::Leave).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(leaves(&me), 1);
    assert!(!me.calls.has_active_timer());
    wait(60_000).await;
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 1);

    // Leaving before the gateway answers is just as final.
    me.signal.answer.store(false, Ordering::SeqCst);
    me.join(guild_room(ROOM)).await;
    me.send(CallCmd::Leave).await;
    me.signal.own_state(Some(GUILD), Some(ROOM), json!({}));
    me.signal.voice_server(Some(GUILD), ROOM);
    wait(1000).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_voice_socket_that_cannot_open_ends_the_call_without_retrying() {
    let server = server();
    let mut me = Client::new(&server).await;
    *lock(&me.sockets.dialing) = Dialing::Refuse;
    me.join(guild_room(ROOM)).await;
    wait(60_000).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 1);
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(leaves(&me), 1);
}

#[tokio::test(start_paused = true)]
async fn without_reconnect_losing_the_gateway_ends_the_call_without_sending_anything() {
    let server = server();
    for reconnecting_event in [false, true] {
        let mut settings = settings(MicMode::VoiceActivity);
        settings.auto_reconnect = false;
        let setup = Setup {
            settings,
            ..Setup::default()
        };
        let (mut me, _peer) = pair(&server, setup).await;
        let sent = me.signal.log().len();
        if reconnecting_event {
            me.gateway("RECONNECTING", json!({})).await;
        } else {
            me.signal.hook().disconnected(SystemTime::now());
            settle().await;
        }
        assert_eq!(me.phase(), None);
        assert_eq!(me.devices.mic(), None);
        assert_eq!(me.devices.output(), None);
        assert_eq!(me.signal.log().len(), sent);
        assert!(!me.failures().is_empty());

        // Nothing rejoins when the connection returns.
        me.gateway("RESUMED", json!({})).await;
        wait(60_000).await;
        assert_eq!(me.phase(), None);
        assert_eq!(me.signal.log().len(), sent);
        _peer.calls.shutdown().await;
        me.calls.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_needs_a_ready_gateway() {
    let server = server();
    let mut me = Client::with(
        &server,
        Setup {
            ready: false,
            ..Setup::default()
        },
    )
    .await;
    me.join(guild_room(ROOM)).await;
    assert_eq!(me.phase(), None);
    assert!(me.signal.log().is_empty());
    assert_eq!(me.failures().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn offline_mode_refuses_before_anything_is_built() {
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
    me.join(dm()).await;
    assert_eq!(me.guard.refused_attempts(), 2);
    assert!(!me.guard.real_attempted());
    assert!(me.signal.log().is_empty());
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), 0);
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(me.devices.output(), None);
    assert_eq!(
        me.failures(),
        ["Network access is disabled in offline mode."; 2]
    );

    // The local rehearsal needs no network.
    me.join(CallTarget::Local).await;
    assert_eq!(me.phase(), Some(Phase::Ready));
    assert!(me.muted());
    assert_eq!(me.devices.captures(), 0);
}

#[tokio::test(start_paused = true)]
async fn shutting_down_for_an_account_switch_closes_everything() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    me.calls.shutdown().await;
    (&mut me.task).await.unwrap();
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.output(), None);
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    // The leave went out on the old account before shutdown returned.
    assert_eq!(leaves(&me), 1);
    assert!(!me.calls.has_active_timer());
    // The disconnect sound, as for any account switch.
    assert_eq!(me.cues.played().last(), Some(&Cue::Disconnect));
    let mut updates = me;
    assert_eq!(updates.phase(), None);
}

#[tokio::test(start_paused = true)]
async fn another_accounts_ready_ends_the_call() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    me.gateway("READY", ready_payload("999")).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.output(), None);
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_handle_closes_the_devices() {
    let server = server();
    let (me, _peer) = pair(&server, Setup::default()).await;
    let (devices, task) = (me.devices.clone(), me.task);
    drop(me.calls);
    task.await.unwrap();
    assert_eq!(devices.mic(), None);
    assert_eq!(devices.output(), None);
}

#[tokio::test(start_paused = true)]
async fn a_rejected_session_ends_the_call_and_sends_nothing_more() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    *lock(&me.signal.refuse_state) = Some(Error::SessionRejected(Rejection::Verification));
    me.send(CallCmd::Mute(true)).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.mic(), None);
    assert_eq!(me.devices.output(), None);
    assert!(
        me.failures()
            .contains(&"Verify your account in Discord.".into())
    );
    // The leave is attempted at most once; no further join is possible.
    let sent = me.signal.log().len();
    me.join(guild_room(ROOM)).await;
    wait(60_000).await;
    assert_eq!(me.signal.log().len(), sent);
}

#[tokio::test(start_paused = true)]
async fn a_refused_voice_state_stops_the_call_and_is_not_retried() {
    let server = server();
    let mut me = Client::new(&server).await;
    *lock(&me.signal.refuse_state) = Some(Error::Invalid("refused"));
    me.join(guild_room(ROOM)).await;
    wait(60_000).await;
    assert_eq!(me.phase(), None);
    assert_eq!(me.devices.captures(), 0);
    // One join and one leave.
    assert_eq!(me.signal.states().len(), 2);
    assert!(
        me.failures()
            .contains(&"Voice state update failed. Audio stopped.".into())
    );
}

#[tokio::test(start_paused = true)]
async fn declining_stops_the_ring_and_opens_nothing() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.gateway(
        "CALL_CREATE",
        json!({ "channel_id": DM, "voice_states": [{ "user_id": PEER }], "ringing": [ME] }),
    )
    .await;
    assert_eq!(me.cues.played(), [Cue::Incoming]);
    assert!(me.calls.has_active_timer());
    *lock(&me.signal.refuse_stop) = Some(Error::NotConnected);
    me.send(CallCmd::Decline { channel: DM.into() }).await;
    assert_eq!(me.snapshot().incoming, None);
    assert_eq!(me.signal.log(), [Action::StopRinging(DM.into())]);
    assert!(me.cues.ring_stops.load(Ordering::SeqCst) > 0);
    assert!(
        me.notices()
            .contains(&"Couldn’t decline on other devices.".into())
    );
    assert_eq!(me.devices.captures(), 0);
    assert_eq!(me.devices.output(), None);
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn a_deleted_call_ends_ours_and_its_late_copy_spares_the_next() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.join(dm()).await;
    wait(100).await;
    me.signal
        .dispatch("CALL_DELETE", json!({ "channel_id": DM }));
    settle().await;
    assert_eq!(me.phase(), None);
    me.join(dm()).await;
    wait(100).await;
    // The queued copy of the old delete arrives only now.
    me.gateway("CALL_DELETE", json!({ "channel_id": DM })).await;
    assert!(me.call().is_some(), "{:?}", me.failures());
}

#[tokio::test(start_paused = true)]
async fn voice_dispatches_that_beat_ready_are_applied_after_it() {
    let server = server();
    let mut me = Client::with(
        &server,
        Setup {
            ready: false,
            ..Setup::default()
        },
    )
    .await;
    me.signal.dispatch(
        "VOICE_STATE_UPDATE",
        json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": PEER, "self_mute": true }),
    );
    settle().await;
    me.gateway("READY", ready_payload(ME)).await;
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    let call = me.call().unwrap();
    let peer = call.participants.iter().find(|p| &*p.id == PEER);
    assert!(peer.is_some_and(|p| p.muted), "{:?}", call.participants);
}
