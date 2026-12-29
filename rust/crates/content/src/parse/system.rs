//! The lines Discord clients write for system message types.

use super::{number, parse_time};
use aaacord_types::json::Json;
use chrono::{DateTime, Utc};
use serde_json::Value;

const JOIN_LINES: [(&str, &str); 13] = [
    ("", " joined the party."),
    ("", " is here."),
    ("Welcome, ", ". We hope you brought pizza."),
    ("A wild ", " appeared."),
    ("", " just landed."),
    ("", " just slid into the server."),
    ("", " just showed up!"),
    ("Welcome ", ". Say hi!"),
    ("", " hopped into the server."),
    ("Everyone welcome ", "!"),
    ("Glad you're here, ", "."),
    ("Good to see you, ", "."),
    ("Yay you made it, ", "!"),
];

/// The welcome line for a new member, chosen by the join time as Discord does.
pub fn join_text(author: &str, at: DateTime<Utc>) -> String {
    let (before, after) = JOIN_LINES[at.timestamp_millis().rem_euclid(13) as usize];
    format!("{before}{author}{after}")
}

/// Whether the client writes the text of this message type itself.
pub fn is_system_message(kind: i32) -> bool {
    matches!(
        kind,
        1..=12 | 14..=18 | 21 | 22 | 25 | 27..=32 | 36..=39 | 44 | 52..=55 | 58..=62 | 65 | 67 | 68
    )
}

/// The payload field a system line is built from, when it needs one. A partial
/// update without it must not rewrite the line.
pub(super) fn system_text_input(kind: i32) -> Option<&'static str> {
    Some(match kind {
        1 | 2 | 59..=61 => "mentions",
        3 => "call",
        4 | 8..=12 | 18 | 27 | 28 | 31 | 36 | 52..=54 | 65 | 68 => "content",
        21 => "referenced_message",
        25 => "role_subscription_data",
        32 => "application",
        44 => "purchase_notification",
        _ => return None,
    })
}

fn or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

fn call_text(msg: &Value, author: &str, at: DateTime<Utc>) -> String {
    let Some(end) = parse_time(msg.field("call").str_("ended_timestamp")) else {
        return format!("{author} started a call.");
    };
    let seconds = (end - at).num_seconds().max(0);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let length = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    };
    format!("{author} started a call that lasted {length}.")
}

/// `None` for message types whose text is the author's own.
pub fn system_text(msg: &Value, kind: i32, author: &str, at: DateTime<Utc>) -> Option<String> {
    if !is_system_message(kind) {
        return None;
    }
    let content = msg.str_("content");
    let mention = msg
        .list("mentions")
        .iter()
        .map(Json::display_name)
        .find(|name| !name.is_empty())
        .unwrap_or("someone");
    let applicant = or(
        msg.field("join_request").field("user").display_name(),
        "Someone",
    );
    let boosts = if content.is_empty() {
        String::new()
    } else {
        format!(" {content} times")
    };
    Some(match kind {
        1 => format!("{author} added {mention} to the group."),
        2 => format!("{author} removed {mention} from the group."),
        3 => call_text(msg, author, at),
        4 if content.is_empty() => format!("{author} removed the custom group name."),
        4 => format!("{author} changed the channel name: {content}."),
        5 => format!("{author} changed the channel icon."),
        6 => format!("{author} pinned a message to this channel."),
        7 => join_text(author, at),
        8 => format!("{author} just boosted the server{boosts}!"),
        9..=11 => format!(
            "{author} just boosted the server{boosts}! The server has achieved Level {}!",
            kind - 8
        ),
        12 => format!(
            "{author} has added {content} to this channel. Its most important updates will show up here."
        ),
        14 => "This server has been removed from Server Discovery because it no longer passes all the requirements. Check Server Settings for more details.".into(),
        15 => "This server is eligible for Server Discovery again and has been automatically relisted!".into(),
        16 => "This server has failed Discovery activity requirements for 1 week. If this server fails for 4 weeks in a row, it will be automatically removed from Discovery.".into(),
        17 => "This server has failed Discovery activity requirements for 3 weeks. If this server fails for 1 more week, it will be removed from Discovery.".into(),
        18 => format!("{author} started a thread: {content}. See all threads."),
        21 => or(
            msg.field("referenced_message").str_("content"),
            "Sorry, we couldn't load the first message in this thread",
        )
        .into(),
        22 => "Wondering who to invite?\nStart by inviting anyone who can help you build the server!".into(),
        25 => {
            let data = msg.field("role_subscription_data");
            let tier = or(data.str_("tier_name"), "a role");
            let months = number(data, "total_months_subscribed").unwrap_or(0);
            let verb = if data.flag("is_renewal") { "renewed" } else { "joined" };
            let plural = if months == 1 { "" } else { "s" };
            format!("{author} {verb} {tier} and has been a subscriber of this server for {months} month{plural}!")
        }
        27 => format!("{author} started {content}"),
        28 => format!("{author} ended {content}"),
        29 => format!("{author} is now a speaker."),
        30 => format!("{author} requested to speak."),
        31 => format!("{author} changed the Stage topic: {content}"),
        32 => {
            let app = or(msg.field("application").str_("name"), "a deleted application");
            format!("{author} upgraded {app} to premium for this server!")
        }
        36 => format!("{author} enabled security actions until {content}."),
        37 => format!("{author} disabled security actions."),
        38 => format!("{author} reported a raid in this server."),
        39 => format!("{author} reported a false alarm in this server."),
        44 => {
            let product = msg
                .field("purchase_notification")
                .field("guild_product_purchase")
                .str_("product_name");
            format!("{author} has purchased {}!", or(product, "a server product"))
        }
        52 => format!("{applicant}'s application to {content} was approved! Welcome!"),
        53 => format!("{applicant}'s application to {content} was rejected."),
        54 => format!("{applicant}'s application to {content} has been withdrawn."),
        55 => format!("{author} activated HD Splash Potion"),
        58 => format!("{author} deleted the message"),
        59 => format!("{author} timed out {mention}"),
        60 => format!("{author} kicked {mention}"),
        61 => format!("{author} banned {mention}"),
        62 => format!("{author} resolved this flag"),
        65 if content.is_empty() => format!("{author} started a voice hangout."),
        65 => format!("{author} started a voice hangout in {content}."),
        67 => format!("{author} accepted your friend request."),
        68 if content.is_empty() => format!("{author} mentioned a media item."),
        68 => content.into(),
        _ => return None,
    })
}
