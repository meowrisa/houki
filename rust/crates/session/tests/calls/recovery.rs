//! Losing a connection: what the call survives, what it recovers from by itself and
//! what still ends it at once.

use crate::server::{Server, lock};
use crate::support::*;
use aaacord_net::Error;
use aaacord_session::calls::contract::{CallCmd, Phase};
use aaacord_voice::cues::Cue;
use serde_json::json;
use std::sync::atomic::Ordering;

const GATEWAY_LOST: &str = "Disconnected. Rejoin voice to continue.";
const MOVED: &str = "Left or moved out of the voice channel.";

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
    let heard = sounds(&me);

    drop_gateway(&mut me).await;
    me.signal.renew_session();
    me.gateway("READY", ready_payload(ME)).await;
    wait(3000).await;
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    assert_eq!(me.call().unwrap().started_at, started);
    assert!(me.muted() && me.devices.mic().is_none());
    assert_eq!((joins(&me) >= 2, leaves(&me)), (true, 0));
    assert_eq!(sounds(&me), heard);
}

#[tokio::test(start_paused = true)]
async fn a_new_session_does_not_take_the_call_from_another_device() {
    let server = server();
    let mut me = alone(&server).await;
    drop_gateway(&mut me).await;
    me.signal.renew_session();
    let mut ready = ready_payload(ME);
    ready["guilds"][0]["voice_states"] =
        json!([{ "user_id": ME, "channel_id": OTHER_ROOM, "session_id": "phone" }]);
    let sent = me.signal.states().len();
    me.gateway("READY", ready).await;
    wait(60_000).await;
    assert!(me.call().is_none());
    assert_eq!(me.failures(), [MOVED]);
    assert_eq!(me.signal.states().len(), sent);
}
