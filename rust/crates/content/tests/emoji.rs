use aaacord_content::emoji::*;
use serde_json::json;
use std::io::Cursor;

#[test]
fn segmentation() {
    for one in [
        "😀",
        "❤️",
        "👍🏽",
        "👩‍💻",
        "🏳️‍🌈",
        "❤️‍🔥",
        "1️⃣",
        "#⃣",
        "🇯🇵",
        "🏴\u{e0067}\u{e0062}\u{e007f}",
        "👨‍👩‍👧‍👦",
    ] {
        assert_eq!(read_emoji(one, 0), Some(one.len()), "{one}");
        assert_eq!(split(one), [(one, true)]);
    }
    assert_eq!(read_emoji("1", 0), None);
    assert_eq!(read_emoji("\u{1f1ef}a", 0), None);
    assert_eq!(read_emoji("é", 1), None, "not a boundary");
    assert_eq!(read_emoji("a", 9), None);
    assert_eq!(
        split("日本 😀 go 123"),
        [("日本 ", false), ("😀", true), (" go 123", false)]
    );
    assert_eq!(split("👍\u{200d}x"), [("👍", true), ("\u{200d}x", false)]);
}

#[test]
fn twemoji_asset_names() {
    assert_eq!(twemoji_names("❤️"), ["2764-fe0f.png", "2764.png"]);
    assert_eq!(twemoji_names("1️⃣"), ["31-fe0f-20e3.png", "31-20e3.png"]);
    assert_eq!(twemoji_names("🐾"), ["1f43e.png"]);
    assert_eq!(twemoji_names("😶‍🌫️")[0], "1f636-200d-1f32b-fe0f.png");
}

#[test]
fn bundled_archive_covers_the_catalog() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../assets/twemoji-17.0.3.zip"
    ))
    .unwrap();
    let mut archive = TwemojiArchive::open(Cursor::new(bytes)).unwrap();
    for emoji in ["❤️", "🏳️‍🌈", "1️⃣", "🐾", "🤍", "🪱", "🫨", "👍🏽"]
    {
        assert!(
            archive.png(emoji).unwrap().starts_with(b"\x89PNG"),
            "{emoji}"
        );
    }
    let mut names = std::collections::HashSet::new();
    for (key, emoji) in discord_shortcodes() {
        assert!(names.insert(key), "{key} is listed twice");
        assert_eq!(read_emoji(emoji, 0), Some(emoji.len()), "{key}");
        assert!(archive.contains(emoji), "{key}");
        assert_eq!(resolve_discord_emoji_key(key).as_deref(), Some(emoji));
    }
    for emoji in COMMON {
        assert!(discord_shortcodes().any(|(_, v)| v == *emoji), "{emoji}");
        assert!(archive.contains(emoji), "{emoji}");
    }
    assert!(archive.png("x").is_none() && !archive.contains("../../etc"));
    assert!(TwemojiArchive::open(Cursor::new(b"not a zip".to_vec())).is_err());
}

#[test]
fn custom_tokens_are_bounded_and_ascii() {
    let party = parse_custom("<a:party:123456789012345678>").unwrap();
    assert!(party.animated && &*party.name == "party" && &*party.id == "123456789012345678");
    assert_eq!(
        custom_url(&party, 64),
        "https://cdn.discordapp.com/emojis/123456789012345678.gif?size=64"
    );
    assert_eq!(custom_token(&party), "<a:party:123456789012345678>");
    assert!(
        !parse_custom("<:party:123456789012345678>")
            .unwrap()
            .animated
    );
    for bad in [
        "<:x:123>",
        "<:party:123456789012345678901>",
        "<:party:١٢٣>",
        "<:party:123>\n",
        "<A:party:123>",
        "<:party:>",
    ] {
        assert!(parse_custom(bad).is_none(), "{bad}");
    }
    let found: Vec<_> = custom_tokens("a <:party:123> b <a:wave:456> c <:x:1> <A:party:123>")
        .map(|(at, len, _)| (at, len))
        .collect();
    assert_eq!(found, [(2, 12), (17, 12)]);
    assert_eq!(
        display_text("Hi <:party:123> <a:wave:456> <:x:1> <A:party:123>"),
        "Hi :party: :wave: <:x:1> <A:party:123>"
    );
    let list = parse_emoji_list(&json!({"emojis":[
        {"id":"123","name":"ok","animated":true},{"id":"123","name":"x"},{"id":"123456789012345678901","name":"longid"},
        {"id":"12a","name":"badid"},{"id":"456","name":"a".repeat(33)}]}));
    assert_eq!(list.len(), 1);
    assert!(&*list[0].name == "ok" && list[0].animated);
}

#[test]
fn catalog_search_and_usage() {
    let joy = entry_for("😂");
    assert_eq!(
        (joy.name.as_str(), joy.shortcode().as_str()),
        ("joy", "joy")
    );
    assert!(entry_for("😅").matches("smile sweat") && entry_for("😅").matches("😅"));
    assert!(!joy.matches("frown"));
    assert_eq!(entry_for("<:party:1234>").name, "party");
    assert_eq!(name_of("🫥"), "🫥");

    let mut usage = std::collections::HashMap::new();
    for i in 0..205 {
        record_usage(&mut usage, &format!("t{i:03}"));
    }
    record_usage(&mut usage, "😂");
    record_usage(&mut usage, "😂");
    assert_eq!(usage.len(), 200);
    assert_eq!(frequent_entries(&usage).len(), 32);
    assert_eq!(frequent_entries(&usage)[0].token, "😂");
}

#[test]
fn discord_settings_keys_and_labels() {
    for (key, token) in [
        ("cat", "🐱"),
        (" :CAT: ", "🐱"),
        ("sob", "😭"),
        ("eyes", "👀"),
        ("purple_heart", "💜"),
        ("+1", "👍"),
        ("thumbsup", "👍"),
        ("heart", "❤️"),
        ("white_check_mark", "✅"),
        ("thumbsup::skin-tone-3", "👍🏽"),
        (":v::skin-tone-1:", "✌🏻"),
        ("😭", "😭"),
        ("100", "💯"),
        ("1234", "🔢"),
        ("moyai", "🗿"),
        ("rose", "🌹"),
        ("flag_jp", "🇯🇵"),
        ("rainbow_flag", "🏳️‍🌈"),
        ("frowning", "😦"),
        ("slight_smile", "🙂"),
        // Discord's names, not the picker's: its cross, up and calendar are others.
        ("cross", "✝️"),
        ("up", "🆙"),
        ("calendar", "📆"),
        ("cityscape", "🏙️"),
        ("thermometer", "🌡️"),
        ("thumbsup_tone3", "👍🏽"),
        ("v_tone5", "✌🏿"),
        ("woman_technologist::skin-tone-2", "👩🏼‍💻"),
        ("people_holding_hands_tone1", "🧑🏻‍🤝‍🧑🏻"),
        ("kiss", "💋"),
        ("kiss_tone1", "💏🏻"),
    ] {
        assert_eq!(resolve_discord_emoji_key(key).as_deref(), Some(token));
    }
    for key in [
        "1079817757913346101",
        "not_real_emoji",
        "thumbsup::skin-tone-6",
        "thumbsup_tone6",
        "not_real_tone1",
        "flag_zz",
        "grinning big eyes",
        "grinning_big_eyes",
        "😭😭",
    ] {
        assert_eq!(resolve_discord_emoji_key(key), None);
    }
    for (token, name) in [
        ("🐱", "cat"),
        ("😭", "sob"),
        ("❤️", "heart"),
        ("❤", "heart"),
        ("🗿", "moyai"),
        ("✝️", "cross"),
        ("💯", "100"),
        ("👍🏽", "thumbsup::skin-tone-3"),
        ("👩🏼‍💻", "woman_technologist::skin-tone-2"),
        ("🤷", "person_shrugging"),
        ("<:party:123456789012345678>", "party"),
    ] {
        assert_eq!(discord_shortcode(token).as_deref(), Some(name));
    }
}
