//! Losing a connection: what the call survives, what it recovers from by itself and
//! what still ends it at once.

use crate::server::{Server, lock};
use crate::support::*;
use aaacord_net::Error;
use aaacord_session::calls::contract::{CallCmd, Phase};
use aaacord_voice::audio::MicMode;
use aaacord_voice::cues::Cue;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

const GATEWAY_LOST: &str = "Disconnected. Rejoin voice to continue.";
const MOVED: &str = "Left or moved out of the voice channel.";
const SERVER_CHANGED: &str = "Voice server changed. Rejoin when available.";

fn closed(code: u16) -> String {
    format!("Voice disconnected ({code}). Try rejoining.")
}

fn leaves(client: &Client) -> usize {
    let states = client.signal.states();
    states.iter().filter(|s| s.channel.is_none()).count()
}

fn joins(client: &Client) -> usize {
    client.signal.states().len() - leaves(client)
}

fn sounds(client: &Client) -> usize {
    let played = client.cues.played();
    let call = |c: &&Cue| matches!(c, Cue::Join | Cue::Leave | Cue::Disconnect | Cue::Outgoing);
    played.iter().filter(call).count()
}

/// Alone in the guild room.
async fn alone(server: &Server) -> Client {
    let mut me = Client::new(server).await;
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    assert_eq!(
        me.phase(),
        Some(Phase::WaitingForPeers),
        "{:?}",
        me.failures()
    );
    me
}

/// The gateway socket ended and `listen` is about to retry.
async fn drop_gateway(me: &mut Client) {
    me.signal.hook().disconnected();
    settle().await;
    me.gateway("RECONNECTING", json!({ "seconds": 2 })).await;
}

#[tokio::test(start_paused = true)]
async fn a_gateway_blip_keeps_the_call_and_its_transport() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    let started = me.call().unwrap().started_at;
    let (opened, heard) = (me.sockets.opened.load(Ordering::SeqCst), sounds(&me));
    assert!(me.devices.mic().is_some());

    drop_gateway(&mut me).await;
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    assert!(me.devices.mic().is_some(), "the media path is separate");
    let sent = me.signal.states().len();
    me.send(CallCmd::Mute(true)).await;
    assert_eq!(me.signal.states().len(), sent, "nothing to send it on");
    wait(20_000).await;

    me.gateway("RESUMED", json!({})).await;
    let states = me.signal.states();
    assert_eq!(states.len(), sent + 1, "the latest state, once");
    assert!(states[sent].self_mute && states[sent].channel.is_some());
    wait(120_000).await;
    assert_eq!(me.phase(), Some(Phase::Ready));
    assert_eq!(me.call().unwrap().started_at, started);
    assert_eq!(me.sockets.opened.load(Ordering::SeqCst), opened);
    assert_eq!(sounds(&me), heard);
    assert!(me.failures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_stays_away_ends_the_call_and_leaves_once_back() {
    let server = server();
    let mut me = alone(&server).await;
    drop_gateway(&mut me).await;
    wait(30_000).await;
    // Another failed attempt does not extend the deadline.
    drop_gateway(&mut me).await;
    assert!(me.call().is_some());
    wait(31_000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [GATEWAY_LOST]);
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    assert_eq!(leaves(&me), 0);
    me.gateway("RESUMED", json!({})).await;
    assert_eq!(leaves(&me), 1);
    wait(60_000).await;
    assert_eq!((joins(&me), me.call().is_none()), (1, true));
}

#[tokio::test(start_paused = true)]
async fn a_kick_missed_in_the_gap_is_applied_and_nothing_rejoins() {
    let server = server();
    let mut me = alone(&server).await;
    drop_gateway(&mut me).await;
    // The replayed dispatch, then a second drop before RESUMED.
    me.signal.own_state(Some(GUILD), None, json!({}));
    settle().await;
    drop_gateway(&mut me).await;
    assert!(me.call().is_some(), "held until the gateway is back");
    me.gateway("RESUMED", json!({})).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [MOVED]);
    wait(60_000).await;
    assert_eq!((joins(&me), leaves(&me)), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn leaving_in_a_gap_sends_the_leave_when_the_gateway_is_back() {
    let server = server();
    let mut me = alone(&server).await;
    drop_gateway(&mut me).await;
    me.send(CallCmd::Leave).await;
    assert!(me.call().is_none() && me.failures().is_empty());
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    assert_eq!(leaves(&me), 0);
    me.gateway("RESUMED", json!({})).await;
    assert_eq!(leaves(&me), 1);
    wait(60_000).await;
    assert_eq!((joins(&me), me.call().is_none()), (1, true));
}

#[tokio::test(start_paused = true)]
async fn a_refused_state_write_is_published_after_the_resume() {
    let server = server();
    let mut me = alone(&server).await;
    // The socket died under the write, before the engine heard of it.
    *lock(&me.signal.refuse_state) = Some(Error::NotConnected);
    me.send(CallCmd::Deafen(true)).await;
    assert!(me.call().is_some(), "{:?}", me.failures());
    *lock(&me.signal.refuse_state) = None;
    drop_gateway(&mut me).await;
    me.gateway("RESUMED", json!({})).await;
    assert!(me.signal.states().last().unwrap().self_deaf);
    assert!(me.call().is_some() && me.failures().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_new_gateway_session_rejoins_the_channel_muted() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    let started = me.call().unwrap().started_at;
    let (heard, joined) = (sounds(&me), joins(&me));

    drop_gateway(&mut me).await;
    me.signal.renew_session();
    me.gateway("READY", ready_payload(ME)).await;
    wait(3000).await;
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    assert_eq!(me.call().unwrap().started_at, started);
    assert!(me.muted() && me.devices.mic().is_none());
    assert_eq!((joins(&me), leaves(&me)), (joined + 1, 0));
    assert_eq!(sounds(&me), heard);
}

#[tokio::test(start_paused = true)]
async fn a_new_session_does_not_take_the_call_from_another_device() {
    // Listed in this server, listed in another one, or seen just before the gap.
    for case in 0..3 {
        let server = server();
        let mut me = alone(&server).await;
        let phone = json!({ "user_id": ME, "channel_id": OTHER_ROOM, "session_id": "phone" });
        if case == 2 {
            let mut state = phone.clone();
            state["guild_id"] = "200".into();
            me.signal.dispatch("VOICE_STATE_UPDATE", state);
            settle().await;
        }
        drop_gateway(&mut me).await;
        me.signal.renew_session();
        let mut ready = ready_payload(ME);
        match case {
            0 => ready["guilds"][0]["voice_states"] = json!([phone]),
            1 => {
                ready["guilds"] = json!([
                    { "id": GUILD, "voice_states": [] },
                    { "id": "200", "voice_states": [phone] },
                ]);
            }
            _ => {}
        }
        let sent = me.signal.states().len();
        me.gateway("READY", ready).await;
        wait(60_000).await;
        assert!(me.call().is_none(), "{case}");
        assert_eq!(me.failures(), [MOVED], "{case}");
        assert_eq!(me.signal.states().len(), sent, "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_moved_server_is_followed_without_leaving() {
    let server = server();
    let (mut me, mut peer) = pair(&server, Setup::default()).await;
    let started = me.call().unwrap().started_at;
    let heard = sounds(&me);

    me.signal
        .move_server(GUILD, json!("moved.discord.media"), "second");
    // The old server hangs up on us at about the same moment.
    lock(&server).close(ME, 4014);
    wait(1000).await;
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    assert!(me.muted() && me.devices.mic().is_none());
    assert_eq!(me.call().unwrap().started_at, started);
    let urls = lock(&me.sockets.urls).clone();
    assert!(
        urls.last().unwrap().contains("moved.discord.media"),
        "{urls:?}"
    );
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 1);
    assert_eq!(leaves(&me), 0);
    assert_eq!(sounds(&me), heard);
    peer.drain();
    wait(6000).await;
    assert_eq!(me.phase(), Some(Phase::Ready));
}

#[tokio::test(start_paused = true)]
async fn a_server_being_reallocated_is_waited_for() {
    let server = server();
    let mut me = alone(&server).await;
    me.signal.move_server(GUILD, Value::Null, "second");
    settle().await;
    assert_eq!(me.phase(), Some(Phase::Resuming), "{:?}", me.failures());
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    wait(5000).await;
    me.signal
        .move_server(GUILD, json!("moved.discord.media"), "third");
    wait(1000).await;
    assert_eq!(me.phase(), Some(Phase::WaitingForPeers));
    assert_eq!(leaves(&me), 0);
    wait(60_000).await;

    // No replacement: the wait is bounded.
    me.signal.move_server(GUILD, Value::Null, "third");
    wait(14_000).await;
    assert!(me.call().is_some());
    wait(2000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [SERVER_CHANGED]);
    assert_eq!(leaves(&me), 1);
}

#[tokio::test(start_paused = true)]
async fn what_a_resume_cannot_fix_is_rejoined() {
    for code in [4006, 4009] {
        let server = server();
        let (mut me, _peer) = pair(&server, Setup::default()).await;
        let started = me.call().unwrap().started_at;
        let (heard, joined) = (sounds(&me), joins(&me));
        lock(&server).close(ME, code);
        settle().await;
        assert_eq!(me.phase(), Some(Phase::Resuming), "{:?}", me.failures());
        assert!(me.devices.mic().is_none());
        assert_eq!((joins(&me), leaves(&me)), (joined, 0), "not at once");
        wait(1500).await;
        assert_eq!((joins(&me), leaves(&me)), (joined, 1), "leave, then join");
        // The echo of our own leave is not a kick.
        me.signal.own_state(Some(GUILD), None, json!({}));
        wait(1500).await;
        assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
        assert_eq!((joins(&me), leaves(&me)), (joined + 1, 1));
        assert!(me.signal.states().last().unwrap().self_mute);
        assert_eq!(me.call().unwrap().started_at, started);
        assert!(me.muted() && me.devices.mic().is_none());
        assert_eq!(sounds(&me), heard);
        assert!(me.failures().is_empty());
        _peer.calls.shutdown().await;
        me.calls.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn rejoins_are_spaced_and_bounded() {
    let server = server();
    let mut me = alone(&server).await;
    // A stable stretch does not count.
    wait(61_000).await;
    for (attempt, delay) in [1_000u64, 5_000, 15_000].into_iter().enumerate() {
        lock(&server).close(ME, 4006);
        wait(delay - 500).await;
        assert_eq!(leaves(&me), attempt, "not before {delay} ms");
        wait(1000).await;
        assert_eq!((joins(&me), leaves(&me)), (attempt + 1, attempt + 1));
        wait(1000).await;
        assert_eq!(joins(&me), attempt + 2);
        assert_eq!(
            me.phase(),
            Some(Phase::WaitingForPeers),
            "{:?}",
            me.failures()
        );
    }
    // What first went wrong is the reason given.
    lock(&server).close(ME, 4009);
    wait(60_000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [closed(4006)]);
    assert_eq!(joins(&me), 4);
}

#[tokio::test(start_paused = true)]
async fn a_minute_connected_restores_the_attempts() {
    let server = server();
    let mut me = alone(&server).await;
    for _ in 0..5 {
        wait(61_000).await;
        lock(&server).close(ME, 4006);
        wait(3000).await;
        assert_eq!(
            me.phase(),
            Some(Phase::WaitingForPeers),
            "{:?}",
            me.failures()
        );
    }
    assert_eq!(joins(&me), 6);
}

#[tokio::test(start_paused = true)]
async fn refusals_are_never_rejoined() {
    for code in [4004, 4011, 4012, 4016, 4017] {
        let server = server();
        let mut me = alone(&server).await;
        lock(&server).close(ME, code);
        wait(60_000).await;
        assert!(me.call().is_none(), "{code}");
        assert_eq!(joins(&me), 1, "{code}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_4014_waits_for_the_main_gateway_to_say_why() {
    // Kicked.
    let first = server();
    let mut me = alone(&first).await;
    lock(&first).close(ME, 4014);
    wait(1000).await;
    assert!(me.call().is_some());
    me.signal.own_state(Some(GUILD), None, json!({}));
    wait(60_000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [MOVED]);
    assert_eq!((joins(&me), leaves(&me)), (1, 0));

    // The server moved.
    let second = server();
    let mut me = alone(&second).await;
    lock(&second).close(ME, 4014);
    wait(1000).await;
    me.signal
        .move_server(GUILD, json!("moved.discord.media"), "second");
    wait(10_000).await;
    assert_eq!(
        me.phase(),
        Some(Phase::WaitingForPeers),
        "{:?}",
        me.failures()
    );
    assert_eq!((joins(&me) >= 1, leaves(&me)), (true, 0));

    // Neither.
    let third = server();
    let mut me = alone(&third).await;
    lock(&third).close(ME, 4014);
    wait(4000).await;
    assert!(me.call().is_some());
    wait(2000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [closed(4014)]);
    wait(60_000).await;
    assert_eq!(joins(&me), 1);
}

#[tokio::test(start_paused = true)]
async fn leaving_during_a_rejoin_cancels_it() {
    let server = server();
    let mut me = alone(&server).await;
    lock(&server).close(ME, 4006);
    settle().await;
    assert!(me.call().is_some());
    me.send(CallCmd::Leave).await;
    assert!(me.call().is_none() && me.failures().is_empty());
    wait(60_000).await;
    assert_eq!(joins(&me), 1);
    assert_eq!(me.sockets.open.load(Ordering::SeqCst), 0);
    assert!(!me.calls.has_active_timer());
}

#[tokio::test(start_paused = true)]
async fn a_loss_while_the_gateway_is_away_rejoins_after_the_resume() {
    let server = server();
    let mut me = alone(&server).await;
    drop_gateway(&mut me).await;
    lock(&server).close(ME, 4006);
    wait(10_000).await;
    assert!(me.call().is_some());
    assert_eq!((joins(&me), leaves(&me)), (1, 0));
    me.gateway("RESUMED", json!({})).await;
    wait(3000).await;
    assert_eq!(
        me.phase(),
        Some(Phase::WaitingForPeers),
        "{:?}",
        me.failures()
    );
    assert_eq!((joins(&me), leaves(&me)), (2, 1));
}

#[tokio::test(start_paused = true)]
async fn a_kick_after_a_transport_loss_is_never_rejoined() {
    // With the gateway live, and replayed after a gap.
    for gap in [false, true] {
        let server = server();
        let mut me = alone(&server).await;
        if gap {
            drop_gateway(&mut me).await;
        }
        lock(&server).close(ME, 4006);
        settle().await;
        me.signal.own_state(Some(GUILD), None, json!({}));
        if gap {
            wait(10_000).await;
            me.gateway("RESUMED", json!({})).await;
        }
        wait(60_000).await;
        assert!(me.call().is_none(), "{gap}");
        assert_eq!(me.failures(), [MOVED]);
        assert_eq!((joins(&me), leaves(&me)), (1, 0));
    }

    // A 4014 that a new gateway session can no longer explain.
    let server = server();
    let mut me = alone(&server).await;
    drop_gateway(&mut me).await;
    lock(&server).close(ME, 4014);
    settle().await;
    me.signal.renew_session();
    me.gateway("READY", ready_payload(ME)).await;
    wait(60_000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [closed(4014)]);
    assert_eq!(joins(&me), 1);
}

#[tokio::test(start_paused = true)]
async fn a_call_another_device_took_over_is_never_rejoined() {
    let server = server();
    let mut me = alone(&server).await;
    me.signal.dispatch(
        "VOICE_STATE_UPDATE",
        json!({ "guild_id": GUILD, "channel_id": OTHER_ROOM, "user_id": ME, "session_id": "phone" }),
    );
    settle().await;
    lock(&server).close(ME, 4006);
    wait(60_000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [MOVED]);
    assert_eq!((joins(&me), leaves(&me)), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn an_empty_private_call_survives_the_end_our_leave_causes() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.join(dm()).await;
    wait(100).await;
    assert_eq!(
        me.phase(),
        Some(Phase::WaitingForPeers),
        "{:?}",
        me.failures()
    );
    lock(&server).close(ME, 4006);
    wait(1500).await;
    assert_eq!(leaves(&me), 1);
    me.signal.own_state(None, None, json!({}));
    me.signal
        .dispatch("CALL_DELETE", json!({ "channel_id": DM }));
    wait(1500).await;
    assert_eq!(
        me.phase(),
        Some(Phase::WaitingForPeers),
        "{:?}",
        me.failures()
    );
    assert_eq!(me.signal.rings(), 1, "never again");
    // A real end still counts.
    me.signal
        .dispatch("CALL_DELETE", json!({ "channel_id": DM }));
    wait(60_000).await;
    assert!(me.call().is_none());
    assert_eq!(joins(&me), 2);
}

#[tokio::test(start_paused = true)]
async fn without_auto_reconnect_a_loss_ends_the_call() {
    for loss in 0..3 {
        let server = server();
        let mut settings = settings(MicMode::VoiceActivity);
        settings.auto_reconnect = false;
        let mut me = Client::with(
            &server,
            Setup {
                settings,
                ..Setup::default()
            },
        )
        .await;
        me.join(guild_room(ROOM)).await;
        wait(100).await;
        match loss {
            0 => lock(&server).close(ME, 4006),
            1 => lock(&server).close(ME, 4014),
            _ => me
                .signal
                .move_server(GUILD, json!("moved.discord.media"), "second"),
        }
        wait(100).await;
        assert!(me.call().is_none(), "{loss}");
        wait(60_000).await;
        assert_eq!(joins(&me), 1, "{loss}");
    }
}
