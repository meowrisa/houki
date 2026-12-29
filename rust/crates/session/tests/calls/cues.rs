//! Which call sounds reach the player, and where.

use crate::server::lock;
use crate::support::*;
use aaacord_session::calls::contract::{CallCmd, CallTarget};
use aaacord_session::calls::{CallSettings, CuePlayer, DeviceCues};
use aaacord_voice::audio::MicMode;
use aaacord_voice::cues::{Cue, Sound, Source};
use aaacord_voice::devices::fake::FakeDevices;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn peer_state(channel: Option<&str>) -> Value {
    json!({ "guild_id": GUILD, "channel_id": channel, "user_id": PEER })
}

const TOGGLES: [CallCmd; 4] = [
    CallCmd::Mute(true),
    CallCmd::Mute(false),
    CallCmd::Deafen(true),
    CallCmd::Deafen(false),
];

#[tokio::test(start_paused = true)]
async fn joining_alone_plays_the_join_sound_once() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.join(guild_room(ROOM)).await;
    wait(5000).await;
    assert_eq!(me.cues.played(), [Cue::Join]);
    // Asking again for the same channel is not a second join.
    me.join(guild_room(ROOM)).await;
    assert_eq!(me.cues.played(), [Cue::Join]);
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_does_not_repeat_the_join_sound() {
    let server = server();
    let (me, _peer) = pair(&server, Setup::default()).await;
    let before = me.cues.played();
    // Our own join, then the other participant.
    assert_eq!(before, [Cue::Join, Cue::Join]);
    lock(&server).interrupt(ME);
    wait(3000).await;
    assert_eq!(lock(&server).count(ME, 7), 1, "resumed");
    assert_eq!(me.cues.played(), before);
}

#[tokio::test(start_paused = true)]
async fn each_mute_and_deafen_change_sounds_once() {
    let server = server();
    let (mut me, _peer) = pair(&server, Setup::default()).await;
    let start = me.cues.played().len();
    // Repeating a command changes nothing; deafening also mutes but is one change.
    for command in TOGGLES {
        me.send(command.clone()).await;
        me.send(command).await;
    }
    assert_eq!(
        me.cues.played()[start..],
        [Cue::Mute, Cue::Unmute, Cue::Deafen, Cue::Undeafen]
    );
}

#[tokio::test(start_paused = true)]
async fn outside_a_call_a_toggle_plays_the_sound_it_asks_for() {
    let server = server();
    let mut me = Client::new(&server).await;
    for cue in [Cue::Mute, Cue::Unmute, Cue::Deafen, Cue::Undeafen] {
        me.send(CallCmd::Cue(cue)).await;
    }
    assert_eq!(
        me.cues.played(),
        [Cue::Mute, Cue::Unmute, Cue::Deafen, Cue::Undeafen]
    );
}

#[tokio::test(start_paused = true)]
async fn push_to_talk_server_mutes_and_new_options_are_silent() {
    let server = server();
    let mut prefs = settings(MicMode::PushToTalk);
    prefs.voice.background_ptt = true;
    let (mut me, _peer) = pair(
        &server,
        Setup {
            settings: prefs.clone(),
            ..Setup::default()
        },
    )
    .await;
    let before = me.cues.played();
    for down in [true, false] {
        me.keys.press(down);
        me.send(CallCmd::Talk(down)).await;
        wait(400).await;
    }
    for muted in [true, false] {
        me.signal
            .own_state(Some(GUILD), Some(ROOM), json!({ "mute": muted }));
        wait(100).await;
    }
    // Changing the talk mode mutes by itself.
    prefs.voice.mode = MicMode::VoiceActivity;
    me.calls.settings(prefs);
    wait(100).await;
    assert!(me.muted());
    assert_eq!(me.cues.played(), before);
}

#[tokio::test(start_paused = true)]
async fn the_mute_sound_toggle_leaves_the_others_alone() {
    let server = server();
    let mut prefs = settings(MicMode::VoiceActivity);
    prefs.sounds.mute_enabled = false;
    let (mut me, _peer) = pair(
        &server,
        Setup {
            settings: prefs,
            ..Setup::default()
        },
    )
    .await;
    for command in TOGGLES {
        me.send(command).await;
    }
    me.send(CallCmd::Cue(Cue::Mute)).await;
    assert_eq!(me.cues.played(), [Cue::Join, Cue::Join]);
}

#[tokio::test(start_paused = true)]
async fn the_join_toggle_and_the_voice_master_are_respected() {
    for (voice, expected) in [
        (
            true,
            vec![Cue::Mute, Cue::Unmute, Cue::Deafen, Cue::Undeafen],
        ),
        (false, Vec::new()),
    ] {
        let server = server();
        let mut prefs = settings(MicMode::VoiceActivity);
        prefs.sounds.join_enabled = false;
        prefs.sounds.voice_sounds = voice;
        let (mut me, _peer) = pair(
            &server,
            Setup {
                settings: prefs,
                ..Setup::default()
            },
        )
        .await;
        for command in TOGGLES {
            me.send(command).await;
        }
        assert_eq!(me.cues.played(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn others_joining_and_leaving_reach_the_player() {
    let server = server();
    let mut me = Client::new(&server).await;
    me.join(guild_room(ROOM)).await;
    wait(100).await;
    for channel in [Some(ROOM), None] {
        me.signal
            .dispatch("VOICE_STATE_UPDATE", peer_state(channel));
        settle().await;
    }
    assert_eq!(me.cues.played(), [Cue::Join, Cue::Join, Cue::Leave]);
}

#[tokio::test(start_paused = true)]
async fn sounds_go_to_the_chosen_output() {
    let server = server();
    let mut prefs = settings(MicMode::VoiceActivity);
    prefs.voice.output = "headset".into();
    let mut me = Client::with(
        &server,
        Setup {
            settings: prefs,
            ..Setup::default()
        },
    )
    .await;
    me.join(CallTarget::Local).await;
    me.send(CallCmd::Cue(Cue::Mute)).await;
    assert_eq!(*lock(&me.cues.output), "headset");
}

#[test]
fn the_device_player_opens_the_chosen_output() {
    let devices = FakeDevices::new();
    devices.unplug("gone");
    let mut player = DeviceCues::new(Arc::new(devices.clone()));
    let opens = |player: &mut DeviceCues, chosen: &str, expected: &str| {
        player.set_output(chosen);
        let sound = Sound {
            source: Source::Builtin(Cue::Join),
            volume: 80,
        };
        player.play(sound, false);
        let wait = |done: &dyn Fn() -> bool| {
            for _ in 0..500 {
                if done() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("{chosen}: {:?}", devices.output());
        };
        wait(&|| devices.output().as_deref() == Some(expected));
        // It closes again by itself.
        wait(&|| devices.output().is_none());
    };
    opens(&mut player, "headset", "headset");
    // A device that is gone falls back to the default one.
    opens(&mut player, "gone", "");
}

#[test]
fn the_stored_switch_reaches_the_engine() {
    let mut stored = aaacord_state::Settings::default();
    let mapped = |s: &aaacord_state::Settings| {
        CallSettings::new(s, &Default::default())
            .sounds
            .mute_enabled
    };
    assert!(mapped(&stored));
    stored.mute_sounds.0 = false;
    assert!(!mapped(&stored));
}
