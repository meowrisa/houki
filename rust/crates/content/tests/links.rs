use aaacord_content::links::*;
use aaacord_types::{Attachment, Embed, Media, Post};
use chrono::DateTime;

fn post(text: &str) -> Post {
    Post::new("1", "2", "Mika", text, DateTime::UNIX_EPOCH)
}

fn media(url: &str) -> Option<Media> {
    Some(Media {
        url: url.into(),
        ..Default::default()
    })
}

fn url(text: &str) -> Url {
    web_link(text).unwrap()
}

#[test]
fn origins() {
    for bad in [
        "https://cdn.discordapp.com.invalid/attachments/test",
        "https://cdn.discordapp.com/not-media",
        "http://cdn.discordapp.com/attachments/a",
        "https://cdn.discordapp.com:8443/attachments/a",
        "https://cdn.jsdelivr.net/gh/twitter/twemoji@14.0.2/assets/72x72/1f600.png",
        "https://cdn.discordapp.com/attachments/../private",
    ] {
        assert!(!is_cdn(&url(bad)), "{bad}");
    }
    assert!(is_cdn(&url(
        "https://cdn.discordapp.com/emojis/123.png?size=64"
    )));
    assert!(is_cdn(&url(
        "https://images-ext-1.discordapp.net/external/a/b.gif"
    )));
    assert!(
        is_embed_media(&url("https://media.tenor.com/a.mp4"))
            && is_embed_media(&url("https://media2.giphy.com/a.gif"))
    );
    assert!(
        !is_embed_media(&url("https://tenor.com/a.gif"))
            && !is_embed_media(&url("https://evilmedia.giphy.com.example/a.gif"))
    );
    for bad in [
        "file:///private",
        "https://somebody@example.org/",
        "javascript:alert(1)",
        "https:example.org",
        "https://e.org/\n",
    ] {
        assert!(web_link(bad).is_none(), "{bad}");
    }
    assert!(safe_remote_url(&format!("https://e.org/{}", "a".repeat(2048))).is_none());
}

#[test]
fn discord_links() {
    let link = |text: &str| discord_link(&url(text));
    let channel = link("HTTPS://DISCORD.COM/channels/111/222/").unwrap();
    assert!(channel.message_id.is_none() && channel.matches_room(false, Some("111")));
    assert!(
        !channel.matches_room(true, None)
            && !channel.matches_room(false, Some("999"))
            && !channel.matches_room(false, None)
    );
    let dm = link("https://ptb.discord.com/channels/@me/333/555?foo=bar#frag").unwrap();
    assert!(
        dm.guild_id.is_none()
            && dm.message_id.as_deref() == Some("555")
            && dm.matches_room(true, None)
    );
    for host in ["canary.discord.com", "discordapp.com"] {
        assert!(link(&format!("https://{host}/channels/111/222")).is_some());
    }
    for bad in [
        "https://discord.gg/channels/111/222",
        "https://evil.discord.com/channels/111/222",
        "https://discord.com.evil.example/channels/111/222",
        "http://discord.com/channels/111/222",
        "https://discord.com:8443/channels/111/222",
        "https://discord.com/channels/111/abc",
        "https://discord.com/channels/111/222/abc",
        "https://discord.com/channels/abc/222",
        "https://discord.com/channels/111/222222222222222222222",
        "https://discord.com/channels/111/222/444/555",
        "https://discord.com/channels/111",
        "https://discord.com/",
    ] {
        assert!(link(bad).is_none(), "{bad}");
    }
    assert_eq!(
        channel_link(None, "3", Some("4")),
        "https://discord.com/channels/@me/3/4"
    );
}

#[test]
fn invites() {
    for (input, code) in [
        ("abc123", "abc123"),
        ("https://discord.gg/abc123", "abc123"),
        ("discord.gg/abc123?event=1", "abc123"),
        ("https://discord.com/invite/abc-123", "abc-123"),
        ("https://discordapp.com/invite/abc_123", "abc_123"),
        (" HTTPS://DISCORD.GG/Xy ", "Xy"),
    ] {
        assert_eq!(invite_code(input).as_deref(), Some(code), "{input}");
    }
    for bad in [
        "https://example.com/invite/abc123",
        "https://discord.gg/",
        "",
        "bad code!",
        "a",
        "https://discord.com/abc123",
        "ftp://discord.gg/abc",
    ] {
        assert_eq!(invite_code(bad), None, "{bad}");
    }
}

#[test]
fn gif_resolution() {
    for direct in [
        "https://media.tenor.com/abc/anim.gif",
        "https://cdn.discordapp.com/attachments/1/2/party.gif",
        "https://media.tenor.com/abc/anim.mp4",
        "https://i.giphy.com/abc.gif",
    ] {
        assert_eq!(resolve_gif(direct).as_deref(), Some(direct));
    }
    let giphy = |id: &str| format!("https://media.giphy.com/media/{id}/giphy.gif");
    assert_eq!(
        resolve_gif("https://giphy.com/gifs/cat-l0HlHFRbmaZtBRhXG"),
        Some(giphy("l0HlHFRbmaZtBRhXG"))
    );
    for page in [
        "https://giphy.com/gifs/3o7aCTfyhYawdOXcFW",
        "https://giphy.com/embed/3o7aCTfyhYawdOXcFW",
        "https://giphy.com/media/3o7aCTfyhYawdOXcFW/giphy.gif",
    ] {
        assert_eq!(resolve_gif(page), Some(giphy("3o7aCTfyhYawdOXcFW")));
    }
    for bad in [
        "https://example.com/anim.gif",
        "javascript:alert(1)",
        "https://tenor.com/view/cat-123",
        "https://giphy.com/gifs/short",
    ] {
        assert_eq!(resolve_gif(bad), None, "{bad}");
    }
    assert_eq!(
        gif_links(
            "look https://media.tenor.com/abc/anim.gif and (https://giphy.com/gifs/cat-l0HlHFRbmaZtBRhXG)"
        ),
        [
            "https://media.tenor.com/abc/anim.gif".to_owned(),
            giphy("l0HlHFRbmaZtBRhXG")
        ]
    );
    let saved = message_gifs(&post("https://giphy.com/gifs/cat-l0HlHFRbmaZtBRhXG"));
    assert_eq!(saved.len(), 1);
    assert_eq!(
        (&saved[0].url, saved[0].title.as_str()),
        (&giphy("l0HlHFRbmaZtBRhXG"), "cat")
    );
}

#[test]
fn inline_gifs_are_deduplicated_and_never_reveal_spoilers() {
    let a = "https://media.tenor.com/a.gif";
    let b = "https://media.tenor.com/b.mp4";
    let mut message = post(&format!(
        "{a} {a} {b} https://media.tenor.com/c.gif https://media.tenor.com/d.gif https://media.tenor.com/e.gif"
    ));
    assert_eq!(inline_gifs(&message).len(), 3);
    assert!(inline_gifs(&message)[1].video);
    message.attachments.push(Attachment {
        url: a.into(),
        ..Default::default()
    });
    message.embeds.push(Embed {
        video: media(b),
        ..Default::default()
    });
    let urls: Vec<_> = inline_gifs(&message).into_iter().map(|g| g.url).collect();
    assert!(urls.len() == 3 && urls.iter().all(|u| u != a && u != b));
    message.deleted = true;
    assert!(inline_gifs(&message).is_empty());
    for hidden in [
        format!("|| {a} || `{b}` ``` {a} ```"),
        format!("https://e.org|| {a} ||"),
        format!("**`**||`  {a} ||"),
        format!("> - **|| {a} ||**"),
    ] {
        assert!(inline_gifs(&post(&hidden)).is_empty(), "{hidden}");
    }
    let styled = format!("> - **[cat]({a})**");
    assert_eq!(inline_gifs(&post(&styled)).len(), 1);
}

#[test]
fn message_gifs_from_attachments_embeds_and_links() {
    let file = |name: &str, url: &str, kind: &str| Attachment {
        name: name.into(),
        url: url.into(),
        content_type: kind.into(),
        width: 320,
        height: 200,
        ..Default::default()
    };
    let mut message = post("https://media.example/direct.gif");
    message.attachments = vec![
        file(
            "party cat.gif",
            "https://cdn.discordapp.com/attachments/1/2/party%20cat.gif",
            "image/gif",
        ),
        file(
            "photo.png",
            "https://cdn.discordapp.com/attachments/1/2/photo.png",
            "image/png",
        ),
    ];
    message.embeds = vec![
        Embed {
            kind: "gifv".into(),
            title: "Tenor Dance".into(),
            url: "https://tenor.com/view/dance".into(),
            image: media("https://media.example/dance.gif"),
            video: media("https://media.example/dance.mp4"),
            ..Default::default()
        },
        Embed {
            kind: "image".into(),
            title: "Not a GIF".into(),
            url: "https://example.com".into(),
            ..Default::default()
        },
    ];
    let gifs = message_gifs(&message);
    let found: Vec<_> = gifs
        .iter()
        .map(|g| (g.url.as_str(), g.title.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (
                "https://cdn.discordapp.com/attachments/1/2/party%20cat.gif",
                "party cat"
            ),
            ("https://media.example/dance.gif", "Tenor Dance"),
            ("https://media.example/direct.gif", "direct"),
        ]
    );
    assert!(gifs.iter().all(|g| g.preview_url == g.url));
    let mut unsafe_post = post("javascript:alert(1) https://media.example/notgif.png");
    unsafe_post.attachments = vec![file("bad.gif", "javascript:alert(1)", "image/gif")];
    assert!(message_gifs(&unsafe_post).is_empty());
}

#[test]
fn bare_media_embeds_hide_their_link() {
    let link = "https://tenor.com/view/test-gif-1";
    let mut message = post(link);
    message.embeds = vec![Embed {
        kind: "gifv".into(),
        url: link.into(),
        video: media("https://media.tenor.com/abc/anim.mp4"),
        ..Default::default()
    }];
    assert!(is_bare_media_embed(&message.embeds[0]) && hides_link_text(&message));
    assert!(embed_source(message.embeds[0].video.as_ref().unwrap()).is_some());
    assert!(cdn_source(message.embeds[0].video.as_ref().unwrap()).is_none());
    message.text = format!("check this {link}").into();
    assert!(!hides_link_text(&message));
}
