//! The local demo workspace fixture with fixed ids, text and members.

use crate::settings::Layout;
use crate::workspace::{DM_GROUP_ID, Group, Room, Workspace};
use aaacord_types::{
    Channel, CustomEmoji, DEMO_ID, Id, Member, Post, Reaction, Role, RoomKind, Text, VoiceMember,
};
use chrono::{DateTime, TimeDelta, Utc};

const PIXEL_ART: &str = "Sprites, backgrounds and works in progress";

fn group(space: &mut Workspace, id: &str, name: &str, channels: &[&str]) {
    space.put_group(Group::new(id, name));
    let dm = id == DM_GROUP_ID;
    for &channel_name in channels {
        let kind = if dm { RoomKind::Dm } else { RoomKind::Text };
        let mut channel = Channel::new(format!("{id}/{channel_name}"), channel_name, kind);
        if channel_name == "pixel-art" {
            channel.topic = PIXEL_ART.into();
        }
        if dm {
            let handle = channel_name.to_lowercase();
            channel.recipients = vec![Member {
                id: handle.as_str().into(),
                name: channel_name.into(),
                handle: handle.into(),
                ..Default::default()
            }];
        }
        let mut room = Room::new(channel);
        room.loaded = true;
        space.add_room(id, room);
    }
}

fn voice(space: &mut Workspace, group: &str, slug: &str, name: &str) {
    let mut channel = Channel::new(format!("{group}/{slug}"), name, RoomKind::Voice);
    channel.topic = "Voice chat".into();
    channel.guild_id = Some(group.into());
    let mut room = Room::new(channel);
    room.loaded = true;
    space.add_room(group, room);
}

/// `(id, name, handle, role, bot)` and `(id, name, position, color)`.
fn members(
    space: &mut Workspace,
    group: &str,
    people: &[(&str, &str, &str, &[&str], bool)],
    roles: &[(&str, &str, i32, u32)],
) {
    let Some(group) = space.group_mut(group) else {
        return;
    };
    group.roles = roles
        .iter()
        .map(|&(id, name, position, color)| Role {
            id: id.into(),
            name: name.into(),
            position,
            color,
            hoist: true,
            ..Default::default()
        })
        .collect();
    group.members = people
        .iter()
        .map(|&(id, name, handle, roles, bot)| Member {
            id: id.into(),
            name: name.into(),
            handle: handle.into(),
            roles: roles.iter().map(|&r| r.into()).collect(),
            bot,
            ..Default::default()
        })
        .collect();
}

struct Chat {
    serial: u32,
    now: DateTime<Utc>,
}

impl Chat {
    fn post(&mut self, author: &str, text: &str, minutes_ago: i64) -> Post {
        self.serial += 1;
        Post::new(
            self.serial.to_string(),
            author,
            author,
            text,
            self.now - TimeDelta::minutes(minutes_ago),
        )
    }

    fn say(
        &mut self,
        space: &mut Workspace,
        room: &str,
        author: &str,
        text: &str,
        minutes_ago: i64,
    ) {
        let post = self.post(author, text, minutes_ago);
        add(space, room, post);
    }

    fn react(
        &mut self,
        space: &mut Workspace,
        room: &str,
        author: &str,
        text: &str,
        minutes_ago: i64,
        reactions: &[(&str, u32)],
    ) {
        let mut post = self.post(author, text, minutes_ago);
        post.reactions = reactions
            .iter()
            .map(|&(name, count)| Reaction {
                name: name.into(),
                id: None,
                animated: false,
                count,
                mine: false,
            })
            .collect();
        post.landscape = minutes_ago == 23;
        add(space, room, post);
    }
}

fn add(space: &mut Workspace, room: &str, post: Post) {
    if let Some(room) = space.room_mut(room) {
        room.add(post);
    }
}

fn unread(space: &mut Workspace, room: &str, count: u32) {
    if let Some(room) = space.room_mut(room) {
        room.unread = count;
    }
}

/// Builds the demo. An empty `layout` gets the demo's three starting tabs.
pub fn create(layout: &mut Layout, now: DateTime<Utc>) -> Workspace {
    let mut space = Workspace::new(DEMO_ID, "Local demo");
    let s = &mut space;
    group(
        s,
        DM_GROUP_ID,
        "Direct Messages",
        &["Mika", "Tess", "nico", "Rowan"],
    );
    group(
        s,
        "studio",
        "Nightshift Studio",
        &[
            "announcements",
            "general",
            "pixel-art",
            "gameplay",
            "sound-design",
            "playtesting",
            "off-topic",
        ],
    );
    group(
        s,
        "dev",
        "Systems Club",
        &["news", "general", "cpp", "rust", "graphics", "showcase"],
    );
    group(
        s,
        "fm",
        "Radio Room",
        &["listening", "new-releases", "hardware"],
    );
    if let Some(art) = s.group_mut("studio") {
        art.emojis = vec![
            CustomEmoji {
                name: "relay".into(),
                id: "123456789012345678".into(),
                animated: false,
            },
            CustomEmoji {
                name: "party".into(),
                id: "123456789012345679".into(),
                animated: true,
            },
        ];
    }
    voice(s, "studio", "lounge", "Lounge");
    voice(s, "fm", "green-room", "Green room");
    members(
        s,
        "studio",
        &[
            ("mika", "Mika", "mika", &["admin", "artist"], false),
            ("tess", "Tess", "tess", &["artist"], false),
            ("nico", "nico", "nico", &["artist"], false),
            ("rowan", "Rowan", "rowan", &["member"], false),
            ("pixelbot", "PixelBot", "pixelbot", &["member"], true),
        ],
        &[
            ("admin", "Admin", 3, 0xE67E22),
            ("artist", "Artist", 2, 0x9B59B6),
            ("member", "Member", 1, 0),
        ],
    );
    members(
        s,
        "dev",
        &[
            ("nico", "nico", "nico", &["maintainer"], false),
            ("rowan", "Rowan", "rowan", &["contributor"], false),
            ("mika", "Mika", "mika", &["contributor"], false),
            ("tess", "Tess", "tess", &["member"], false),
            ("buildbot", "BuildBot", "buildbot", &["member"], true),
        ],
        &[
            ("maintainer", "Maintainer", 3, 0x3498DB),
            ("contributor", "Contributor", 2, 0x1ABC9C),
            ("member", "Member", 1, 0),
        ],
    );
    members(
        s,
        "fm",
        &[
            ("mika", "Mika", "mika", &["host"], false),
            ("tess", "Tess", "tess", &["listener"], false),
            ("rowan", "Rowan", "rowan", &["listener"], false),
            ("nico", "nico", "nico", &["listener"], false),
        ],
        &[
            ("host", "Host", 3, 0xE74C3C),
            ("listener", "Listener", 2, 0),
        ],
    );
    if let Some(lounge) = s.room_mut("studio/lounge") {
        for name in ["Mika", "Tess", "nico", "Rowan"] {
            let person = VoiceMember {
                id: name.into(),
                name: name.into(),
                muted: name == "Tess",
                ..Default::default()
            };
            lounge.listeners.insert(name.into(), person);
        }
    }

    let mut chat = Chat { serial: 0, now };
    const ART: &str = "studio/pixel-art";
    chat.say(
        s,
        ART,
        "nico",
        "I pushed the new tile set. The shore pieces should line up now.",
        57,
    );
    chat.say(
        s,
        ART,
        "Mika",
        "Perfect, I was just about to redo the water.",
        53,
    );
    chat.say(
        s,
        ART,
        "Tess",
        "Are you keeping the old palette for the train stop?",
        42,
    );
    chat.say(
        s,
        ART,
        "Mika",
        "Mostly! I shifted the shadows a little bluer so the lights stand out.",
        40,
    );
    chat.react(
        s,
        ART,
        "Rowan",
        "The windows on the far side could flicker on as the sun goes down.",
        36,
        &[("💡", 3)],
    );
    chat.say(
        s,
        ART,
        "nico",
        "I can hook that up to the clock. Which frame is dusk?",
        28,
    );
    chat.react(
        s,
        ART,
        "Mika",
        "Frame 18. Here's the view from the east platform at 7 pm.",
        23,
        &[("🔥", 8), ("💜", 5), ("✨", 2)],
    );
    chat.say(
        s,
        ART,
        "Tess",
        "That reflection is so good. I like the little lights on the ridge.",
        20,
    );
    chat.say(s, ART, "nico", "What resolution is this running at?", 15);
    let mut reply = chat.post(
        "Mika",
        "320 × 144, scaled up with nearest neighbor. All the clouds share one layer.",
        11,
    );
    reply.quote = Some("nico   What resolution is this running at?".into());
    reply.reply_to = s
        .room(ART)
        .and_then(|r| r.messages.last())
        .map(|p| p.id.clone());
    add(s, ART, reply);
    chat.react(
        s,
        ART,
        "Rowan",
        "I just tried it on the handheld. The skyline still reads really well.",
        6,
        &[("👍", 4)],
    );
    chat.say(s, ART, "Tess", "I'll put this in the build for Friday.", 2);
    chat.say(
        s,
        "dm/Mika",
        "Mika",
        "Found the color ramp you asked about. It's in the shared palette.",
        18,
    );
    let mut announcement = chat.post("Rowan", "Playtest starts at eight. Bring headphones!", 12);
    announcement.mentioned_everyone = true;
    add(s, "studio/general", announcement);
    let mut capture = chat.post(
        "nico",
        "The frame capture is ready. The new batcher saves two draw calls.",
        7,
    );
    capture.mentions = vec![(DEMO_ID.into(), "You".into())];
    add(s, "dev/graphics", capture);
    let empty: Vec<(Id, Text)> = s
        .rooms()
        .filter(|r| r.messages.is_empty())
        .map(|r| {
            let author = if r.channel.kind.is_dm() {
                r.channel.name.clone()
            } else {
                "Rowan".into()
            };
            (r.channel.id.clone(), author)
        })
        .collect();
    for (room, author) in empty {
        chat.say(
            s,
            &room,
            &author,
            "This is a local conversation. Try sending a message or opening another tab.",
            30,
        );
    }
    // Keep the demo game invite outside the rooms measured by `src/bench.rs`.
    chat.serial += 1;
    let mut invite = Post::new(
        chat.serial.to_string(),
        "mika",
        "Mika",
        "",
        now - TimeDelta::minutes(5),
    );
    invite.invite = Some(aaacord_types::activity::ActivityInvite {
        kind: aaacord_types::activity::InviteKind::Join,
        party_id: "party-pixel-workshop".into(),
        app_id: Some("100000000000000001".into()),
        name: "Pixel Workshop".into(),
        icon: "".into(),
    });
    add(s, "studio/playtesting", invite);
    unread(s, "studio/general", 3);
    unread(s, "dev/graphics", 2);
    unread(s, "dm/nico", 1);
    unread(s, "fm/new-releases", 4);
    if layout.tabs.is_empty() {
        layout.tabs = [ART, "dm/Mika", "dev/graphics"].map(Id::from).to_vec();
    }
    space
}
