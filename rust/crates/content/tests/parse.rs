//! Message, attachment, embed, and reaction parsing checks.

use aaacord_content::parse::*;
use aaacord_content::plain::{copy_text, size_label};
use aaacord_types::Post;
use chrono::DateTime;
use serde_json::{Value, json};

fn post(value: Value) -> Post {
    parse_post(&value).expect("fixture parses")
}

fn merged(before: &Post, update: Value) -> Post {
    let mut after = before.clone();
    merge_post(&mut after, &update);
    after
}

fn message(id: &str, kind: i32, content: &str) -> Value {
    json!({"id": id, "type": kind, "content": content, "timestamp": "1970-01-01T00:00:13.003+00:00",
           "author": {"id": "5", "username": "mika"}})
}

fn raw() -> Value {
    json!({"id":"66","channel_id":"87","author":{"id":"5","username":"alex","global_name":"Alex"},"member":{"nick":"Pal"},
      "timestamp":"2026-05-02T05:00:00Z","content":"hello <@1>","mentions":[{"id":"1","username":"Me"}],
      "attachments":[{"filename":"SPOILER_harbor.png","id":"82","width":320,"height":144,"size":8192,"content_type":"Image/PNG; charset=x","url":"https://cdn.discordapp.com/attachments/87/82/harbor.png"}],
      "reactions":[{"emoji":{"name":"heart","id":"432"},"count":3,"me":true},{"emoji":{"name":""},"count":2},{"emoji":{"name":"x"},"count":0}],
      "embeds":[{"title":"Link","description":"Body","url":"https://example.com"}]})
}

#[test]
fn message_fields_are_normalized() {
    let post = post(raw());
    assert_eq!(post.nickname.as_deref(), Some("Pal"));
    assert_eq!((&*post.author, &*post.handle), ("Alex", "alex"));
    assert_eq!(post.mentions, vec![("1".into(), "Me".into())]);
    let file = &post.attachments[0];
    assert!(file.is_spoiler() && file.is_image());
    assert_eq!(size_label(file.size), "8.0 KiB");
    assert_eq!(post.embeds[0].title.as_ref(), "Link");
    assert_eq!(post.reactions.len(), 1);
    assert_eq!(post.reactions[0].api_name(), "heart:432");
    assert!(post.reactions[0].mine);
    assert_eq!(post.reactions[0].count, 3);
    assert!(
        post.avatar.is_none()
            && post.reply_to.is_none()
            && post.quote.is_none()
            && post.nonce.is_none()
    );
}

#[test]
fn unreadable_messages_are_errors_not_panics() {
    assert_eq!(parse_post(&json!(null)), Err(ParseError::MissingAuthor));
    assert_eq!(
        parse_post(&json!({"author":{"id":"1"}})),
        Err(ParseError::MissingId)
    );
    assert_eq!(
        parse_post(&json!({"id":"2","author":{"id":"1"},"timestamp":"soon"})),
        Err(ParseError::BadTimestamp)
    );
    // Synthetic ids are fine here.
    let demo = post(
        json!({"id":"m1","author":{"id":"demo"},"timestamp":"2026-01-01T00:00:00Z","content":"hi"}),
    );
    assert_eq!(&*demo.author, "Someone");
}

#[test]
fn replies_carry_a_concealed_quote() {
    let mut value = message("1", 19, "yes");
    value["message_reference"] = json!({"message_id":"9"});
    assert_eq!(
        post(value.clone()).quote.as_deref(),
        Some("Original message unavailable")
    );
    value["referenced_message"] =
        json!({"author":{"global_name":"Tess"},"content":"**bold** ||secret||"});
    let reply = post(value);
    assert_eq!(reply.quote.as_deref(), Some("Tess   Contains a spoiler"));
    assert_eq!(reply.reply_to.as_deref(), Some("9"));
}

#[test]
fn join_lines_follow_the_timestamp() {
    let at = |ms| DateTime::from_timestamp_millis(ms).unwrap();
    assert_eq!(join_text("mika", at(0)), "mika joined the party.");
    assert_eq!(join_text("mika", at(12)), "Yay you made it, mika!");
    assert_eq!(join_text("mika", at(-1)), "Yay you made it, mika!");
    let join = post(message("67", 7, ""));
    assert!(join.synthetic && join.kind == 7);
    assert_eq!(&*join.text, "A wild mika appeared.");
    assert_eq!(merged(&join, json!({"content":""})).text, join.text);
}

#[test]
fn system_messages() {
    let text = |kind, content: &str, extra: Value| {
        let mut value = message("70", kind, content);
        for (key, field) in extra.as_object().unwrap() {
            value[key] = field.clone();
        }
        let post = post(value);
        assert!(post.synthetic);
        post.text.to_string()
    };
    let tess = json!({"mentions":[{"id":"6","username":"tess"}]});
    assert_eq!(text(1, "", tess.clone()), "mika added tess to the group.");
    assert_eq!(
        text(4, "new name", json!({})),
        "mika changed the channel name: new name."
    );
    assert_eq!(
        text(9, "2", json!({})),
        "mika just boosted the server 2 times! The server has achieved Level 1!"
    );
    assert!(
        text(14, "", json!({})).starts_with("This server has been removed from Server Discovery")
    );
    let role = json!({"role_subscription_data":{"tier_name":"Supporter","total_months_subscribed":3,"is_renewal":true}});
    assert_eq!(
        text(25, "", role),
        "mika renewed Supporter and has been a subscriber of this server for 3 months!"
    );
    let request = json!({"join_request":{"user":{"id":"6","username":"tess"}}});
    assert_eq!(
        text(52, "Nightshift", request),
        "tess's application to Nightshift was approved! Welcome!"
    );
    assert_eq!(text(59, "", tess), "mika timed out tess");
    assert_eq!(
        text(67, "", json!({})),
        "mika accepted your friend request."
    );
    let call = json!({"call":{"ended_timestamp":"1970-01-01T01:02:16.003+00:00"}});
    assert_eq!(
        text(3, "", call),
        "mika started a call that lasted 1:02:03."
    );
    assert_eq!(text(3, "", json!({"call":{}})), "mika started a call.");
    assert_eq!(system_text(&json!({}), 19, "a", DateTime::UNIX_EPOCH), None);
}

#[test]
fn partial_updates_keep_what_they_do_not_carry() {
    let renamed = post(message("71", 4, "new name"));
    assert_eq!(
        &*merged(&renamed, json!({"content":"other"})).text,
        "mika changed the channel name: other."
    );
    assert_eq!(merged(&renamed, json!({"pinned":true})).text, renamed.text);
    let before = post(raw());
    let after = merged(&before, json!({"pinned":true,"embeds":[]}));
    assert!(after.pinned && after.embeds.is_empty());
    assert_eq!(
        (
            &after.text,
            &after.reactions,
            &after.mentions,
            &after.attachments
        ),
        (
            &before.text,
            &before.reactions,
            &before.mentions,
            &before.attachments
        )
    );
    let cleared = merged(
        &before,
        json!({"mentions":[],"attachments":[],"reactions":[],"content":""}),
    );
    assert!(
        cleared.mentions.is_empty()
            && cleared.attachments.is_empty()
            && cleared.reactions.is_empty()
    );
    assert!(cleared.text.is_empty());
    let memo = merged(
        &before,
        json!({"attachments":[{"id":"1","filename":"voice-message.ogg","duration_secs":1.5,"content_type":"audio/ogg","waveform":"AA=="}]}),
    );
    let file = &memo.attachments[0];
    assert_eq!(
        (file.duration, &*file.waveform, &*file.content_type),
        (1.5, "AA==", "audio/ogg")
    );
    assert_eq!(
        copy_text(&before),
        "hello <@1>\nhttps://cdn.discordapp.com/attachments/87/82/harbor.png"
    );
}

#[test]
fn empty_messages_get_a_placeholder() {
    let blank = post(message("68", 0, ""));
    assert!(blank.synthetic);
    assert_eq!(&*blank.text, NO_CONTENT);
    assert_eq!(&*merged(&blank, json!({"content":""})).text, NO_CONTENT);
    assert_eq!(&*post(message("69", 46, "")).text, "Poll results.");
}

const COMPONENTS: &str = r###"{"flags":32768,"interaction_metadata":{"application_id":"11"},"edited_timestamp":"2026-05-02T06:00:00Z",
 "components":[{"type":17,"accent_color":16750848,"components":[
   {"type":9,"components":[
     {"type":10,"content":"## DO NOT SEND MESSAGES IN THIS CHANNEL"},
     {"type":10,"content":"This channel is used to catch spam bots."}],
     "accessory":{"type":11,"media":{"proxy_url":"https://media.discordapp.net/attachments/1/2/honey.png","width":80,"height":80}}},
   {"type":14,"spacing":2},{"type":1,"components":[{"type":2,"style":2,"label":"Bans: 76","emoji":{"name":"🍯"},"custom_id":"ban_count"}]}]}]}"###;

fn honey() -> Post {
    let blank = post(
        json!({"id":"20","timestamp":"2026-05-02T05:00:00Z","author":{"id":"10","username":"Honeypot","bot":true},"content":""}),
    );
    merged(&blank, serde_json::from_str(COMPONENTS).unwrap())
}

#[test]
fn component_messages_are_not_placeholders() {
    let honey = honey();
    assert!(
        honey.text.is_empty()
            && !honey.synthetic
            && honey.components_v2()
            && honey.edited
            && honey.bot
    );
    assert_eq!(honey.application_id.as_deref(), Some("11"));
    let container = &honey.components[0];
    assert_eq!(container.color, Some(16_750_848));
    let accessory = container.children[0].accessory.as_ref().unwrap();
    assert_eq!(
        (accessory.kind, accessory.media.as_ref().unwrap().width),
        (11, 80)
    );
    let button = &container.children[2].children[0];
    assert_eq!(&*button.emoji, "🍯");
    assert!(can_interact(&honey, button));
    assert_eq!(
        merged(&honey, json!({"pinned":true})).components,
        honey.components
    );
    assert!(
        merged(&honey, json!({"components":[]}))
            .components
            .is_empty()
    );
}

#[test]
fn rich_embeds_and_classic_components() {
    let blank = honey();
    let classic = merged(&blank, serde_json::from_str(r##"
        {"application_id":"15","flags":64,"embeds":[{"type":"rich","title":"Warning","description":"**Do not post** here.",
          "url":"https://example.org/title","timestamp":"2026-01-01T12:34:00Z","color":1193046,
          "provider":{"name":"Provider","url":"https://example.org"},
          "author":{"name":"A bot","url":"https://example.org/author","icon_url":"https://example.org/a.png"},
          "footer":{"text":"Footer","proxy_icon_url":"https://cdn.discordapp.com/avatars/1/f.png"},
          "thumbnail":{"url":"https://cdn.discordapp.com/attachments/1/2/thumb.png","width":42},
          "image":{"url":"https://example.org/banner.png","proxy_url":"https://media.discordapp.net/attachments/1/2/banner.png","height":108},
          "video":{"url":"https://example.org/video","width":64},
          "fields":[{"name":"Rule","value":"No spam","inline":true},{"name":"Count","value":"76","inline":true}]}],
         "components":[{"type":1,"components":[
          {"type":2,"style":1,"label":"Go","custom_id":"go"},{"type":2,"style":2,"label":"Bans: 76","custom_id":"count"},
          {"type":2,"style":3,"label":"Yes","custom_id":"yes"},{"type":2,"style":4,"label":"No","custom_id":"no","disabled":true},
          {"type":2,"style":5,"label":"Info","url":"https://example.org/info"}]},
          {"type":1,"components":[{"type":2,"style":6},{"type":2,"style":5,"label":"Unsafe","url":"file:///C:/blocked"}]},
          {"type":1,"components":[{"type":3,"custom_id":"pick","placeholder":"Choose one","options":[
           {"label":"First","value":"one","description":"First choice","default":true},{"label":"Second","value":"two"}]}]},
          {"type":5,"custom_id":"users"},{"type":6,"custom_id":"roles","min_values":0,"max_values":3},
          {"type":7,"custom_id":"people"},{"type":8,"custom_id":"channel","channel_types":[0]},{"type":999}]}"##).unwrap());
    let card = &classic.embeds[0];
    assert_eq!(
        (
            &*card.kind,
            card.color,
            &*card.provider,
            &*card.author,
            &*card.footer
        ),
        ("rich", Some(0x123456), "Provider", "A bot", "Footer")
    );
    assert!(card.timestamp.is_some());
    assert_eq!(card.thumbnail.as_ref().unwrap().width, 42);
    assert_eq!(card.image.as_ref().unwrap().height, 108);
    assert_eq!(card.video.as_ref().unwrap().width, 64);
    assert!(card.author_icon.as_ref().unwrap().url.ends_with("a.png"));
    assert!(
        card.footer_icon
            .as_ref()
            .unwrap()
            .proxy_url
            .ends_with("f.png")
    );
    assert!(card.fields.len() == 2 && card.fields.iter().all(|f| f.inline));

    let parts = &classic.components;
    let styles: Vec<i32> = parts
        .iter()
        .take(2)
        .flat_map(|row| &row.children)
        .take(6)
        .map(|c| c.style)
        .collect();
    assert_eq!(styles, [1, 2, 3, 4, 5, 6]);
    let select = &parts[2].children[0];
    assert!(select.options[0].selected && &*select.options[0].description == "First choice");
    assert_eq!((parts[4].min, parts[4].max), (0, 3));
    assert_eq!(parts[6].channel_types, [0]);

    assert!(can_interact(&classic, &parts[0].children[0]));
    assert!(!can_interact(&classic, &parts[0].children[3]), "disabled");
    assert!(
        !can_interact(&classic, &parts[0].children[4]),
        "link button"
    );
    assert!(
        !can_interact(&classic, &parts[1].children[0]),
        "premium button"
    );
    assert!(valid_selection(select, &["two"]));
    assert!(!valid_selection(select, &["Second"]) && !valid_selection(select, &[]));
    assert!(valid_selection(&parts[4], &[]) && valid_selection(&parts[4], &["1", "2"]));
    assert!(!valid_selection(&parts[4], &["1", "1"]) && !valid_selection(&parts[4], &["x"]));
}

#[test]
fn component_count_and_depth_are_bounded() {
    let mut deep = json!({"type":10,"content":"bottom"});
    for _ in 0..40 {
        deep = json!({"type":17,"components":[deep]});
    }
    let parts = parse_components(&json!({"components":[deep]}));
    let (mut level, mut node) = (0, &parts[0]);
    while let Some(child) = node.children.first() {
        (level, node) = (level + 1, child);
    }
    assert_eq!(level, MAX_COMPONENT_DEPTH);

    let row =
        json!({"type":1,"components": vec![json!({"type":2,"style":1,"max_length":9999}); 60]});
    let parts = parse_components(&json!({"components": vec![row; 60]}));
    fn count(parts: &[aaacord_types::Component]) -> usize {
        parts.iter().map(|p| 1 + count(&p.children)).sum()
    }
    assert_eq!(count(&parts), MAX_COMPONENTS as usize);
    assert_eq!(parts[0].children.len(), 40);
    assert_eq!(parts[0].children[0].max_length, 4000);
}

#[test]
fn modals() {
    assert_eq!(parse_modal(&json!({"title":"Bad"})), None);
    assert_eq!(
        parse_modal(&json!({"id":"99","custom_id":"m","application":{"id":"bad"}})),
        None
    );
    let modal = parse_modal(&json!({"id":"901","application":{"id":"15"},"channel_id":"21","guild_id":"22",
        "title":"界".repeat(50),"custom_id":"feedback_modal","components":[
          {"type":1,"components":[{"type":4,"custom_id":"reason","style":1,"label":"Reason",
            "min_length":3,"max_length":40,"required":true,"placeholder":"Short reason"}]},
          {"type":10,"content":"Extra note"},
          {"type":18,"label":"Details","description":"Optional context",
            "component":{"type":4,"custom_id":"details","style":2,"required":false,"value":"prefilled"}}]}))
    .unwrap();
    assert_eq!(
        (
            &*modal.id,
            &*modal.application_id,
            modal.guild_id.as_deref()
        ),
        ("901", "15", Some("22"))
    );
    assert_eq!(modal.title.chars().count(), 45);
    assert_eq!(modal.components.len(), 3);
    let reason = &modal.components[0].children[0];
    assert!(reason.required && reason.min_length == 3 && reason.max_length == 40);
    assert_eq!(&*reason.placeholder, "Short reason");
    let label = &modal.components[2];
    assert_eq!(
        (&*label.text, &*label.description),
        ("Details", "Optional context")
    );
    assert!(!label.children[0].required && &*label.children[0].value == "prefilled");
}

#[test]
fn reaction_events() {
    let mut post = post(raw());
    let heart = json!({"message_id":"66","user_id":"9","emoji":{"name":"heart","id":"432"}});
    let mine = json!({"user_id":"me","emoji":{"name":"🔥"}});
    assert!(apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_ADD",
        &heart,
        "me"
    ));
    assert_eq!((post.reactions[0].count, post.reactions[0].mine), (4, true));
    assert!(apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_ADD",
        &mine,
        "me"
    ));
    // The echo of an already applied change does nothing.
    assert!(!apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_ADD",
        &mine,
        "me"
    ));
    assert_eq!(post.reactions.len(), 2);
    assert!(apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_REMOVE",
        &mine,
        "me"
    ));
    assert!(!apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_REMOVE",
        &mine,
        "me"
    ));
    assert_eq!(post.reactions.len(), 1);
    assert!(apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_REMOVE_EMOJI",
        &heart,
        "me"
    ));
    assert!(post.reactions.is_empty());
    assert!(!apply_reaction_event(
        &mut post,
        "MESSAGE_REACTION_REMOVE_ALL",
        &json!({}),
        "me"
    ));
    let custom = reaction_from_token("<a:wave:123>");
    assert!(custom.animated && custom.id.as_deref() == Some("123") && &*custom.name == "wave");
}

#[test]
fn stickers() {
    let items = json!([
        {"id":"749054660769218631","name":"Wave","tags":"hello, hi,HELLO","format_type":1,"available":true},
        {"id":"749054660769218633","name":"Lottie","format_type":3},
        {"id":"749054660769218634","name":"Gif","format_type":4},
        {"id":"749054660769218635","name":"Gone","available":false},
        {"id":"bad","name":"Bad"}]);
    let stickers = parse_stickers(items.as_array().unwrap(), "847", "Wumpus");
    assert_eq!(stickers.len(), 3);
    assert_eq!(stickers[0].tags.len(), 2);
    assert_eq!(
        sticker_url(&stickers[0]).unwrap(),
        "https://media.discordapp.net/stickers/749054660769218631.png"
    );
    assert_eq!(sticker_url(&stickers[1]), None);
    assert!(sticker_url(&stickers[2]).unwrap().ends_with(".gif"));
    let sent = merged(&post(message("1", 0, "")), json!({"sticker_items": items}));
    assert!(
        sent.text.is_empty() && !sent.synthetic && sent.stickers.len() == 3,
        "only three items are read"
    );
}

#[test]
fn activity_invites_parse_and_preview_without_placeholder() {
    use aaacord_content::plain::{invite_preview, post_preview};
    use aaacord_types::activity::InviteKind;

    let mut join_msg = message("101", 0, "");
    join_msg["activity"] = json!({"type": 1, "party_id": "p-join"});
    join_msg["application"] = json!({"id": "555", "name": "Hades", "icon": "ic_hades"});
    let join_post = post(join_msg);
    assert!(join_post.text.is_empty() && !join_post.synthetic);
    let inv = join_post.invite.as_ref().expect("join invite");
    assert_eq!(inv.kind, InviteKind::Join);
    assert_eq!(&*inv.party_id, "p-join");
    assert_eq!(inv.app_id.as_deref(), Some("555"));
    assert_eq!(&*inv.name, "Hades");
    assert_eq!(&*inv.icon, "ic_hades");
    assert_eq!(post_preview(&join_post), "Invited you to play Hades");

    // Overrides win over application fields, and application_id works without application.
    let mut req_msg = message("102", 0, "");
    req_msg["activity"] = json!({
        "type": 5,
        "party_id": "p-req",
        "name_override": "Celeste",
        "icon_override": "ov_icon"
    });
    req_msg["application_id"] = json!("777");
    let req_post = post(req_msg);
    assert!(req_post.text.is_empty() && !req_post.synthetic);
    let inv = req_post.invite.as_ref().expect("request invite");
    assert_eq!(inv.kind, InviteKind::Request);
    assert_eq!(inv.app_id.as_deref(), Some("777"));
    assert_eq!(&*inv.name, "Celeste");
    assert_eq!(&*inv.icon, "ov_icon");
    assert_eq!(post_preview(&req_post), "Asked to join Celeste");

    // Listen along (Spotify, no application).
    let mut listen_msg = message("103", 0, "");
    listen_msg["activity"] = json!({"type": 3, "party_id": "spotify:42"});
    let listen_post = post(listen_msg);
    assert!(listen_post.text.is_empty() && !listen_post.synthetic);
    let inv = listen_post.invite.as_ref().expect("listen invite");
    assert_eq!(inv.kind, InviteKind::Listen);
    assert!(inv.app_id.is_none());
    assert_eq!(invite_preview(inv), "Invited you to listen along");
    assert_eq!(post_preview(&listen_post), "Invited you to listen along");

    // Unsupported activity types stay None and fall back to NO_CONTENT when empty.
    let mut spectate_msg = message("104", 0, "");
    spectate_msg["activity"] = json!({"type": 2, "party_id": "p-spec"});
    let spectate_post = post(spectate_msg);
    assert!(spectate_post.invite.is_none());
    assert!(spectate_post.synthetic && &*spectate_post.text == NO_CONTENT);

    // merge_post adding an activity clears NO_CONTENT.
    let blank = post(message("105", 0, ""));
    assert!(blank.synthetic && &*blank.text == NO_CONTENT);
    let updated = merged(
        &blank,
        json!({"activity": {"type": 1, "party_id": "p-new"}, "application": {"id": "88", "name": "Hollow Knight"}}),
    );
    assert!(!updated.synthetic && updated.text.is_empty());
    assert_eq!(post_preview(&updated), "Invited you to play Hollow Knight");
}
