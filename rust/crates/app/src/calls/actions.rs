//! What a click or key press may ask of the engine. Each function checks the same
//! conditions the C# client checks, sends at most one user action, and says whether it did.
//! Nothing here is called from hover, focus, rendering or opening a view.

use super::{CallCenter, model};
use crate::store::{Store, StoreEvent};
use aaacord_session::calls::contract::{CallCmd, CallTarget, StartOptions};
use aaacord_state::{Room, settings::sound};
use aaacord_types::{Id, RoomKind};
use aaacord_voice::cues::Cue;
use gpui::{App, Entity};

/// Whether joining `room` is something we may offer: `Join` for a voice channel or a
/// private channel, and nothing while another call is running.
pub fn can_join(center: &CallCenter, room: &Room) -> bool {
    center.available()
        && center.snapshot().call.is_none()
        && room.channel.access.join
        && (room.channel.kind.is_voice() || room.channel.kind.is_dm())
}

/// Why the Join button of `room` is disabled.
pub fn join_blocked(store: &Store, center: &CallCenter, room: &Room) -> Option<&'static str> {
    model::unavailable_reason(store, center).or_else(|| {
        if !room.channel.access.join {
            Some("You don’t have permission to join")
        } else if center.snapshot().call.is_some() {
            Some("Leave your current call to join here")
        } else {
            None
        }
    })
}

/// The join state chosen with the bottom-left icons, or by the voice preferences.
fn start_options(store: &Store, room: &Room, watch: bool) -> StartOptions {
    let settings = store.settings();
    StartOptions {
        can_speak: room.channel.access.speak,
        muted: watch || settings.join_muted || settings.join_deafened,
        deafened: settings.join_deafened,
        watch,
    }
}

fn target(room: &Room) -> Option<CallTarget> {
    let channel = room.channel.id.clone();
    match room.channel.kind {
        RoomKind::Dm | RoomKind::GroupDm => Some(CallTarget::Private { channel }),
        kind if kind.is_voice() => Some(CallTarget::Guild {
            guild: room
                .channel
                .guild_id
                .clone()
                .unwrap_or_else(|| room.group_id.clone()),
            channel,
        }),
        _ => None,
    }
}

/// Saved per-person volumes, which `StartCall` hands to every new call.
fn send_volumes(store: &Store, center: &mut CallCenter) {
    for (user, &percent) in &store.layout().volumes {
        center.send(CallCmd::Volume {
            user: user.clone(),
            percent,
        });
    }
}

fn start(
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    room: &str,
    watch: bool,
    allowed: fn(&CallCenter, &Room) -> bool,
    cx: &mut App,
) -> bool {
    center.update(cx, |center, cx| {
        let store = store.read(cx);
        let Some(room) = store.workspace().room(room) else {
            return false;
        };
        if !allowed(center, room) {
            return false;
        }
        let Some(target) = target(room) else {
            return false;
        };
        let options = start_options(store, room, watch);
        if !center.send(CallCmd::Join { target, options }) {
            return false;
        }
        send_volumes(store, center);
        true
    })
}

/// Whether a click on a voice channel may take us there, leaving another call for it.
pub fn can_switch(center: &CallCenter, room: &Room) -> bool {
    center.available()
        && room.channel.kind.is_voice()
        && room.channel.access.join
        && model::call_in(center.snapshot(), &room.channel.id).is_none()
}

/// Join a voice channel from its row. The engine leaves the current call itself, and only
/// once it can start the new one.
pub fn switch(
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    room: &str,
    cx: &mut App,
) -> bool {
    start(store, center, room, false, can_switch, cx)
}

/// Join a voice channel, or join or start a private call.
pub fn join(store: &Entity<Store>, center: &Entity<CallCenter>, room: &str, cx: &mut App) -> bool {
    start(store, center, room, false, can_join, cx)
}

/// Join muted, only to watch. The caller sends [`CallCmd::Watch`] once connected.
pub(crate) fn join_quietly(
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    room: &str,
    cx: &mut App,
) -> bool {
    start(store, center, room, true, can_join, cx)
}

/// Answers the ringing private channel and brings it to the front.
pub fn answer(
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    channel: &Id,
    cx: &mut App,
) -> bool {
    let sent = center.update(cx, |center, cx| {
        let snapshot = center.snapshot();
        if snapshot.call.is_some() || snapshot.incoming.as_ref() != Some(channel) {
            return false;
        }
        let store = store.read(cx);
        let options = store.workspace().room(channel).map_or(
            StartOptions {
                can_speak: true,
                muted: store.settings().join_muted || store.settings().join_deafened,
                deafened: store.settings().join_deafened,
                watch: false,
            },
            |room| start_options(store, room, false),
        );
        if !center.send(CallCmd::Answer {
            channel: channel.clone(),
            options,
        }) {
            return false;
        }
        send_volumes(store, center);
        true
    });
    if sent && store.read(cx).workspace().room(channel).is_some() {
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Tabs], cx, |space, layout| {
                space.open(channel, layout);
            });
        });
    }
    sent
}

pub fn decline(center: &Entity<CallCenter>, channel: &Id, cx: &mut App) -> bool {
    center.update(cx, |center, _| {
        center.snapshot().incoming.as_ref() == Some(channel)
            && center.send(CallCmd::Decline {
                channel: channel.clone(),
            })
    })
}

/// Leaves, cancels a join or cancels an outgoing ring.
pub fn leave(center: &Entity<CallCenter>, cx: &mut App) -> bool {
    center.update(cx, |center, _| {
        center.snapshot().call.is_some() && center.send(CallCmd::Leave)
    })
}

pub fn toggle_mute(center: &Entity<CallCenter>, cx: &mut App) -> bool {
    center.update(cx, |center, _| {
        let Some(call) = center.snapshot().call.as_ref() else {
            return false;
        };
        let muted = call.muted;
        call.can_toggle_mic && center.send(CallCmd::Mute(!muted))
    })
}

pub fn toggle_deafen(center: &Entity<CallCenter>, cx: &mut App) -> bool {
    center.update(cx, |center, _| {
        let Some(call) = center.snapshot().call.as_ref() else {
            return false;
        };
        let deafened = call.deafened;
        call.can_toggle_deafen && center.send(CallCmd::Deafen(!deafened))
    })
}

pub fn stop_sharing(center: &Entity<CallCenter>, cx: &mut App) -> bool {
    center.update(cx, |center, _| {
        center.snapshot().sharing.is_some() && center.send(CallCmd::StopStream)
    })
}

/// What the bottom-left icons show: in a call the live state, otherwise the join state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelfAudio {
    /// Muted, server muted or deafened.
    pub muted: bool,
    pub deafened: bool,
    pub can_toggle_mic: bool,
    pub can_toggle_deafen: bool,
    pub in_call: bool,
}

impl SelfAudio {
    pub fn mute_name(self) -> &'static str {
        match (self.in_call, self.muted) {
            (true, true) => "Unmute microphone",
            (true, false) => "Mute microphone",
            (false, true) => "Join unmuted",
            (false, false) => "Join muted",
        }
    }

    pub fn deafen_name(self) -> &'static str {
        match (self.in_call, self.deafened) {
            (true, true) => "Undeafen",
            (true, false) => "Deafen",
            (false, true) => "Join undeafened",
            (false, false) => "Join deafened",
        }
    }
}

pub fn self_audio(store: &Store, center: &CallCenter) -> SelfAudio {
    match &center.snapshot().call {
        Some(call) => {
            let deafened = call.deafened || call.server_deafened;
            SelfAudio {
                muted: call.muted || call.server_muted || deafened,
                deafened,
                can_toggle_mic: center.available() && call.can_toggle_mic,
                can_toggle_deafen: center.available() && call.can_toggle_deafen,
                in_call: true,
            }
        }
        // The join state is a setting, so it can be chosen without an engine.
        None => SelfAudio {
            muted: store.settings().join_muted || store.settings().join_deafened,
            deafened: store.settings().join_deafened,
            can_toggle_mic: true,
            can_toggle_deafen: true,
            in_call: false,
        },
    }
}

/// The bottom-left microphone icon.
pub fn self_mute(store: &Entity<Store>, center: &Entity<CallCenter>, cx: &mut App) {
    if center.read(cx).snapshot().call.is_some() {
        toggle_mute(center, cx);
        return;
    }
    let was_deafened = store.read(cx).settings().join_deafened;
    store.update(cx, |store, cx| {
        store.configure(cx, |s| {
            s.join_muted = !s.join_muted;
            if !s.join_muted {
                s.join_deafened = false;
            }
        });
    });
    let settings = store.read(cx).settings();
    let cue = if was_deafened && !settings.join_deafened {
        Cue::Undeafen
    } else if settings.join_muted {
        Cue::Mute
    } else {
        Cue::Unmute
    };
    center.update(cx, |center, _| center.send(CallCmd::Cue(cue)));
}

/// The bottom-left headphones icon.
pub fn self_deafen(store: &Entity<Store>, center: &Entity<CallCenter>, cx: &mut App) {
    if center.read(cx).snapshot().call.is_some() {
        toggle_deafen(center, cx);
        return;
    }
    store.update(cx, |store, cx| {
        store.configure(cx, |s| {
            s.join_deafened = !s.join_deafened;
            if s.join_deafened {
                s.join_muted = true;
            }
        });
    });
    let cue = if store.read(cx).settings().join_deafened {
        Cue::Deafen
    } else {
        Cue::Undeafen
    };
    center.update(cx, |center, _| center.send(CallCmd::Cue(cue)));
}

/// The label of a stored sound choice, as `SoundSettings.Label` words it.
pub fn sound_label(value: &str) -> String {
    let value = sound::normalize(value);
    if value.is_empty() {
        "Default (built-in)".into()
    } else if value == sound::NONE {
        "None".into()
    } else if let Some(cue) = sound::cue(&value) {
        match cue {
            "Incoming" => "Incoming call".into(),
            "Outgoing" => "Outgoing call".into(),
            other => other.into(),
        }
    } else {
        let file = value.rsplit(['\\', '/']).next().unwrap_or(&value);
        format!("Custom: {file}")
    }
}
