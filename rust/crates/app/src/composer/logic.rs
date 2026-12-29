//! The composer's rules without any UI: what Enter does, the length limit, the
//! last message Up edits, and the texts that explain the state.

use aaacord_content::plain::safe_preview;
use aaacord_state::Room;
use aaacord_types::Post;

/// `TextBox.MaxLength`, counted in UTF-16 units as C# counts it.
pub const MAX_LENGTH: usize = 2000;
/// The counter appears once this few units remain.
pub const COUNTER_WITHIN: usize = 200;

pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Units left before the limit, when the counter should show.
pub fn remaining(text: &str) -> Option<usize> {
    let left = MAX_LENGTH.saturating_sub(length(text));
    (left <= COUNTER_WITHIN).then_some(left)
}

/// Keeps a change within the limit by trimming what was just inserted, as a single-line
/// text box cuts a paste. Returns the new text and caret, or `None` when the
/// change already fits.
pub fn limit_change(old: &str, new: &str) -> Option<(String, usize)> {
    if length(new) <= MAX_LENGTH || length(new) <= length(old) {
        return None;
    }
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let (head, tail) = (&new[..prefix], &new[new.len() - suffix..]);
    let mut room = MAX_LENGTH.saturating_sub(length(head) + length(tail));
    let mut inserted = String::new();
    for c in new[prefix..new.len() - suffix].chars() {
        let Some(left) = room.checked_sub(c.len_utf16()) else {
            break;
        };
        room = left;
        inserted.push(c);
    }
    let caret = head.len() + inserted.len();
    Some((format!("{head}{inserted}{tail}"), caret))
}

/// Whether the caret sits inside a ``` block.
pub fn in_code_block(text: &str, caret: usize) -> bool {
    text.get(..caret)
        .is_some_and(|before| before.split("```").count() % 2 == 0)
}

/// Whether Enter sends. `false` leaves it to the text box, which adds a line.
pub fn enter_sends(
    ctrl: bool,
    shift: bool,
    ctrl_send: bool,
    newline_in_code: bool,
    text: &str,
    caret: usize,
) -> bool {
    !shift && (ctrl || !ctrl_send && !(newline_in_code && in_code_block(text, caret)))
}

/// Discord's join, pin, boost and similar rows have no editable text.
fn is_system(kind: i32) -> bool {
    !matches!(kind, 0 | 19 | 20 | 23)
}

/// Whether `post` can be edited by the account `me`.
pub fn editable(post: &Post, me: &str) -> bool {
    &*post.user_id == me
        && !post.text.is_empty()
        && !post.deleted
        && !post.synthetic
        && !is_system(post.kind)
}

pub fn last_own<'a>(room: &'a Room, me: &str) -> Option<&'a std::sync::Arc<Post>> {
    room.messages.iter().rev().find(|post| editable(post, me))
}

/// The line above the box while replying or editing.
pub fn banner(room: &Room) -> Option<String> {
    if room.edit.is_some() {
        return Some("Editing message    ·    Esc to cancel".into());
    }
    room.reply
        .as_ref()
        .map(|post| format!("Replying to {}   {}", post.author, safe_preview(&post.text)))
}

pub fn placeholder(room: Option<&Room>) -> String {
    match room {
        None => "Choose a conversation".into(),
        Some(room) if !room.channel.access.send => "Read only".into(),
        Some(room) => format!("Message {}", room.label()),
    }
}

/// Whether there is something the send button would send.
pub fn can_submit(room: &Room) -> bool {
    let blank = room.draft.trim().is_empty();
    room.channel.access.send
        && !(room.sending && room.send_cancel.is_none())
        && !(blank && (room.edit.is_some() || room.uploads.is_empty() && room.sticker.is_none()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_types::{Channel, RoomKind};
    use chrono::Utc;

    fn post(id: &str, user: &str, text: &str) -> Post {
        Post::new(id, user, user, text, Utc::now())
    }

    #[test]
    fn enter_follows_the_send_settings() {
        // (ctrl, shift, ctrl_send, newline_in_code, text) -> sends
        let cases = [
            (false, false, false, true, "hi", true),
            (false, true, false, true, "hi", false),
            (true, false, false, true, "hi", true),
            (false, false, true, true, "hi", false),
            (true, false, true, true, "hi", true),
            (false, false, false, true, "```\ncode", false),
            (true, false, false, true, "```\ncode", true),
            (false, false, false, false, "```\ncode", true),
            (false, false, false, true, "```a```", true),
        ];
        for (ctrl, shift, ctrl_send, newline, text, expected) in cases {
            assert_eq!(
                enter_sends(ctrl, shift, ctrl_send, newline, text, text.len()),
                expected,
                "{text:?} ctrl={ctrl} shift={shift} ctrl_send={ctrl_send}"
            );
        }
        // Before the fence opens, Enter still sends.
        assert!(enter_sends(false, false, false, true, "a\n```", 1));
    }

    #[test]
    fn limit_cuts_only_what_was_inserted_on_char_boundaries() {
        let old = "a".repeat(1998);
        assert_eq!(limit_change(&old, &(old.clone() + "bb")), None);
        let (text, caret) = limit_change(&old, &(old.clone() + "b😀c")).unwrap();
        // The emoji needs two units and only one is left after "b".
        assert_eq!(text, old.clone() + "b");
        assert_eq!(caret, text.len());
        // Inserted in the middle: the tail survives.
        let new = format!("{}XYZW{}", &old[..5], &old[5..]);
        let (text, caret) = limit_change(&old, &new).unwrap();
        assert_eq!(length(&text), MAX_LENGTH);
        assert_eq!(&text[..7], "aaaaaXY");
        assert_eq!(caret, 7);
        // Multi-byte neighbours never split.
        let old = "é".repeat(1999);
        let (text, _) = limit_change(&old, &(old.clone() + "éé")).unwrap();
        assert_eq!(length(&text), 2000);
        // Shortening an over-long loaded message is never undone.
        let long = "a".repeat(2100);
        assert_eq!(limit_change(&long, &long[1..]), None);
    }

    #[test]
    fn the_counter_appears_near_the_limit() {
        assert_eq!(remaining("hi"), None);
        assert_eq!(remaining(&"a".repeat(1800)), Some(200));
        assert_eq!(remaining(&"😀".repeat(1000)), Some(0));
    }

    #[test]
    fn up_edits_the_newest_own_editable_message() {
        let mut room = Room::new(Channel::new("r", "r", RoomKind::Text));
        room.add(post("1", "me", "first"));
        room.add(post("2", "me", "second"));
        room.add(post("3", "other", "theirs"));
        let mut joined = post("4", "me", "joined");
        joined.kind = 7;
        room.add(joined);
        let mut gone = post("5", "me", "gone");
        gone.deleted = true;
        room.add(gone);
        room.add(post("6", "me", ""));
        assert_eq!(&*last_own(&room, "me").unwrap().text, "second");
        assert!(last_own(&room, "nobody").is_none());
    }

    #[test]
    fn texts_describe_the_room() {
        let mut room = Room::new(Channel::new("r", "general", RoomKind::Text));
        assert_eq!(placeholder(None), "Choose a conversation");
        assert_eq!(placeholder(Some(&room)), "Message #general");
        assert_eq!(banner(&room), None);
        room.reply = Some(post("1", "nico", "what **size**?").into());
        assert_eq!(banner(&room).unwrap(), "Replying to nico   what size?");
        room.channel.access.send = false;
        assert_eq!(placeholder(Some(&room)), "Read only");
    }

    #[test]
    fn something_to_send_is_required() {
        let mut room = Room::new(Channel::new("r", "r", RoomKind::Text));
        assert!(!can_submit(&room));
        room.draft = "  \n ".into();
        assert!(!can_submit(&room));
        room.draft = "hi".into();
        assert!(can_submit(&room));
        room.sending = true;
        assert!(!can_submit(&room));
        room.sending = false;
        room.channel.access.send = false;
        assert!(!can_submit(&room));
    }
}
