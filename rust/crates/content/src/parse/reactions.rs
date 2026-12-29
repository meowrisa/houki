//! Reaction lists and the gateway events that change them.

use super::number;
use crate::emoji::parse_custom;
use aaacord_types::json::Json;
use aaacord_types::{Post, Reaction};
use serde_json::Value;

fn emoji_of(data: &Value) -> Reaction {
    Reaction {
        name: data.text("name"),
        id: data.id("id"),
        animated: data.flag("animated"),
        count: 0,
        mine: false,
    }
}

/// A message's `reactions` array, without empty entries.
pub fn parse_reactions(items: &[Value]) -> Vec<Reaction> {
    items
        .iter()
        .filter_map(|item| {
            let count = number(item, "count").and_then(|n| u32::try_from(n).ok())?;
            let mut reaction = emoji_of(item.field("emoji"));
            reaction.count = count;
            reaction.mine = item.flag("me");
            (!reaction.name.is_empty() && count > 0).then_some(reaction)
        })
        .collect()
}

/// The reaction a picker token stands for, with no count yet.
pub fn reaction_from_token(token: &str) -> Reaction {
    let (name, id, animated) = match parse_custom(token) {
        Some(emoji) => (emoji.name, Some(emoji.id), emoji.animated),
        None => (token.into(), None, false),
    };
    Reaction {
        name,
        id,
        animated,
        count: 0,
        mine: false,
    }
}

/// Adds or removes one person's reaction. `own` marks the signed-in user, whose
/// gateway echo of an already applied change is ignored. Returns whether the
/// message changed.
pub fn apply_reaction(post: &mut Post, emoji: &Reaction, add: bool, own: bool) -> bool {
    let api = emoji.api_name();
    let at = post.reactions.iter().position(|r| r.api_name() == api);
    let mine = at.is_some_and(|at| post.reactions[at].mine);
    if own && mine == add || !add && at.is_none() {
        return false;
    }
    let at = at.unwrap_or_else(|| {
        post.reactions.push(Reaction {
            count: 0,
            mine: false,
            ..emoji.clone()
        });
        post.reactions.len() - 1
    });
    let reaction = &mut post.reactions[at];
    if own {
        reaction.mine = add;
    }
    reaction.count = if add {
        reaction.count.saturating_add(1)
    } else {
        reaction.count.saturating_sub(1)
    };
    if reaction.count == 0 {
        post.reactions.remove(at);
    }
    true
}

/// Removes every reaction of one emoji.
pub fn remove_reaction_emoji(post: &mut Post, emoji: &Reaction) -> bool {
    let (api, before) = (emoji.api_name(), post.reactions.len());
    post.reactions.retain(|r| r.api_name() != api);
    post.reactions.len() != before
}

pub fn clear_reactions(post: &mut Post) -> bool {
    let had = !post.reactions.is_empty();
    post.reactions.clear();
    had
}

/// Applies a `MESSAGE_REACTION_*` dispatch to the message the caller found by its
/// `message_id`. Returns whether the message changed.
pub fn apply_reaction_event(post: &mut Post, kind: &str, data: &Value, self_id: &str) -> bool {
    let emoji = emoji_of(data.field("emoji"));
    let add = match kind {
        "MESSAGE_REACTION_REMOVE_ALL" => return clear_reactions(post),
        "MESSAGE_REACTION_REMOVE_EMOJI" => return remove_reaction_emoji(post, &emoji),
        "MESSAGE_REACTION_ADD" => true,
        "MESSAGE_REACTION_REMOVE" => false,
        _ => return false,
    };
    !emoji.name.is_empty() && apply_reaction(post, &emoji, add, data.str_("user_id") == self_id)
}
