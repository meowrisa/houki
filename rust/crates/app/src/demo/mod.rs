//! Offline sample data and synthetic history for the benchmark.
//! Nothing here comes from or goes to a server.

use crate::{
    art,
    chat_list::{ChatMessage, Picture, Reaction, Reply},
    rich_text::{Link, RichContent, SpanStyle, Tone},
    ui::Presence,
};
use chrono::{DateTime, Duration, Local};
use gpui::{App, px};

/// Device pixels of a 29 px avatar on a display of `scale`.
fn avatar_pixels(scale: f32) -> u32 {
    (29. * scale).round() as u32
}

/// The clock text of a row: the date leads when it is not today.
pub fn clock(at: DateTime<Local>, now: DateTime<Local>) -> String {
    let time = at.format("%-I:%M %p").to_string();
    if at.date_naive() == now.date_naive() {
        time
    } else {
        format!("{}{time}", at.format("%b %-d   "))
    }
}

fn message(
    cx: &mut App,
    scale: f32,
    id: usize,
    author: &str,
    ago: i64,
    body: RichContent,
) -> ChatMessage {
    let now = Local::now();
    let mut message = ChatMessage::new(
        id.to_string(),
        author.to_string(),
        clock(now - Duration::minutes(ago), now),
        body,
    );
    message.color = art::index(author);
    message.avatar = art::portrait(cx, author, avatar_pixels(scale));
    if author == "nico" {
        message.presence = Some(Presence::Idle);
    }
    message
}

fn reaction(emoji: &'static str, count: u32) -> Reaction {
    Reaction {
        emoji: emoji.into(),
        art: None,
        image: None,
        count,
        mine: false,
    }
}

/// The `#pixel-art` conversation.
pub fn conversation(cx: &mut App, scale: f32) -> Vec<ChatMessage> {
    const LINES: [(&str, i64, &str); 12] = [
        (
            "nico",
            57,
            "I pushed the new tile set. The shore pieces should line up now.",
        ),
        ("Mika", 53, "Perfect, I was just about to redo the water."),
        (
            "Tess",
            42,
            "Are you keeping the old palette for the train stop?",
        ),
        (
            "Mika",
            40,
            "Mostly! I shifted the shadows a little bluer so the lights stand out.",
        ),
        (
            "Rowan",
            36,
            "The windows on the far side could flicker on as the sun goes down.",
        ),
        (
            "nico",
            28,
            "I can hook that up to the clock. Which frame is dusk?",
        ),
        (
            "Mika",
            23,
            "Frame 18. Here's the view from the east platform at 7 pm.",
        ),
        (
            "Tess",
            20,
            "That reflection is so good. I like the little lights on the ridge.",
        ),
        ("nico", 15, "What resolution is this running at?"),
        (
            "Mika",
            11,
            "320 × 144, scaled up with nearest neighbor. All the clouds share one layer.",
        ),
        (
            "Rowan",
            6,
            "I just tried it on the handheld. The skyline still reads really well.",
        ),
        ("Tess", 2, "I'll put this in the build for Friday."),
    ];
    let sunset = art::sunset(cx);
    let mut messages: Vec<ChatMessage> = LINES
        .iter()
        .enumerate()
        .map(|(at, (author, ago, text))| {
            message(cx, scale, at + 1, author, *ago, RichContent::plain(text))
        })
        .collect();
    messages[4].reactions = vec![reaction("💡", 3)];
    messages[6].reactions = vec![reaction("🔥", 8), reaction("💜", 5), reaction("✨", 2)];
    messages[6].picture = Some(Picture {
        image: Some(sunset),
        name: "east-platform.png".into(),
        width: px(320.),
        height: px(144.),
    });
    messages[9].reply = Some(Reply {
        message_id: "9".into(),
        text: "nico   What resolution is this running at?".into(),
    });
    messages[10].reactions = vec![reaction("👍", 4)];
    messages
}

/// Messages that exercise every inline style, for the gallery.
pub fn styled(cx: &mut App, scale: f32) -> Vec<ChatMessage> {
    let emoji = art::portrait(cx, "Mika", (18. * scale).round() as u32);
    let jumbo = art::portrait(cx, "Tess", (26. * scale).round() as u32);
    let small = |tone| SpanStyle {
        tone,
        size: Some(11.),
        ..Default::default()
    };
    let inline = RichContent::builder()
        .text("Inline ")
        .emoji(":mika:", emoji.clone(), 18.)
        .text(" emoji sit with the text, ")
        .mention("@Rowan", Some(Link::User("rowan".into())))
        .text(" and ")
        .mention("@here", None)
        .text(" are mentions, ")
        .url("links", "https://example.invalid/")
        .text(" open, and ")
        .code("cargo test")
        .text(" is code. ")
        .emoji(":mika:", emoji.clone(), 18.)
        .emoji(":mika:", emoji, 18.)
        .build();
    let styles = RichContent::builder()
        .bold("Bold")
        .text(", ")
        .styled(
            "italic",
            SpanStyle {
                italic: true,
                ..Default::default()
            },
        )
        .text(", ")
        .styled(
            "underlined",
            SpanStyle {
                underline: true,
                ..Default::default()
            },
        )
        .text(", ")
        .styled(
            "struck",
            SpanStyle {
                strike: true,
                ..Default::default()
            },
        )
        .text(" and ")
        .spoiler(1, |b| b.text("a hidden ending"))
        .text(".\n")
        .styled(
            "┃  ",
            SpanStyle {
                tone: Tone::Faint,
                ..Default::default()
            },
        )
        .text("A quoted line, then small print.\n")
        .styled("Small print under the quote.", small(Tone::Faint))
        .build();
    let jumbo = RichContent::builder()
        .emoji(":tess:", jumbo.clone(), 26.)
        .text(" ")
        .emoji(":tess:", jumbo, 26.)
        .build();
    let long = RichContent::plain(
        "Aurora_over_the_east_platform_with_all_cloud_layers_and_no_spaces_at_all_so_it_has_to_break_somewhere_in_the_middle_of_the_word_v2_final.png",
    );
    let mut messages = vec![
        message(cx, scale, 101, "Rowan", 9, inline),
        message(cx, scale, 102, "nico", 8, styles),
        message(cx, scale, 103, "Tess", 7, jumbo),
        message(cx, scale, 104, "Mika", 6, long),
        message(
            cx,
            scale,
            105,
            "BuildBot",
            5,
            RichContent::plain("Nightly build passed."),
        ),
        message(
            cx,
            scale,
            106,
            "Mika",
            4,
            RichContent::plain("This one was taken back."),
        ),
    ];
    messages[3].edited = true;
    messages[3].pinned = true;
    messages[4].app = true;
    messages[4].reactions = vec![Reaction {
        mine: true,
        ..reaction("✅", 1)
    }];
    messages[5].deleted = true;
    messages
}

/// `count` varied messages with stable content, for scrolling measurements.
pub fn synthetic(cx: &mut App, scale: f32, count: usize) -> Vec<ChatMessage> {
    const AUTHORS: [&str; 4] = ["nico", "Mika", "Tess", "Rowan"];
    const WORDS: [&str; 12] = [
        "tile", "palette", "shore", "dusk", "platform", "frame", "shadow", "light", "layer",
        "cloud", "handheld", "build",
    ];
    let emoji = art::portrait(cx, "Mika", (18. * scale).round() as u32);
    let sunset = art::sunset(cx);
    (0..count)
        .map(|n| {
            let length = 4 + (n * 7) % 43;
            let text: Vec<&str> = (0..length)
                .map(|word| WORDS[(n + word * 5) % WORDS.len()])
                .collect();
            let mut body = RichContent::builder().text(&text.join(" "));
            if n % 5 == 0 {
                body = body
                    .text(" ")
                    .emoji(":mika:", emoji.clone(), 18.)
                    .text(" ok");
            }
            if n % 11 == 0 {
                body = body
                    .text(" ")
                    .mention("@Rowan", Some(Link::User("rowan".into())))
                    .text(" ")
                    .url("notes", "https://example.invalid/notes");
            }
            let ago = (count - n) as i64;
            let mut message = message(cx, scale, n, AUTHORS[n % AUTHORS.len()], ago, body.build());
            if n % 13 == 0 {
                message.reactions = vec![reaction("🔥", 1 + (n % 9) as u32)];
            }
            if n % 17 == 0 {
                message.reply = Some(Reply {
                    message_id: n.saturating_sub(1).to_string().into(),
                    text: "nico   What resolution is this running at?".into(),
                });
            }
            if n % 41 == 0 {
                message.picture = Some(Picture {
                    image: Some(sunset.clone()),
                    name: "east-platform.png".into(),
                    width: px(320.),
                    height: px(144.),
                });
            }
            message
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    #[test]
    fn older_days_carry_their_date() {
        let now = Local.with_ymd_and_hms(2026, 3, 4, 21, 30, 0).unwrap();
        assert_eq!(clock(now - Duration::minutes(34), now), "8:56 PM");
        assert_eq!(clock(now - Duration::days(2), now), "Mar 2   9:30 PM");
    }
}
