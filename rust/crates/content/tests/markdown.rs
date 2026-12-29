//! The AST for message text, from the C# formatting and mention checks.

use aaacord_content::markdown::*;
use aaacord_content::plain::safe_preview;
use aaacord_content::times::TimestampStyle;
use std::time::{Duration, Instant};

fn inlines(text: &str) -> Vec<Inline> {
    match parse(text).as_slice() {
        [Block::Paragraph(content)] => content.clone(),
        other => panic!("not one paragraph: {other:?}"),
    }
}

fn t(text: &str) -> Inline {
    Inline::Text(text.into())
}

#[test]
fn styles_nest() {
    assert_eq!(
        inlines("a **b** *c* __d__ ~~e~~ `f`"),
        [
            t("a "),
            Inline::Bold(vec![t("b")]),
            t(" "),
            Inline::Italic(vec![t("c")]),
            t(" "),
            Inline::Underline(vec![t("d")]),
            t(" "),
            Inline::Strikethrough(vec![t("e")]),
            t(" "),
            Inline::Code("f".into()),
        ]
    );
    assert_eq!(
        inlines("***x***"),
        [Inline::Bold(vec![Inline::Italic(vec![t("x")])])]
    );
    assert_eq!(
        inlines("__**日本語 🐾**__"),
        [Inline::Underline(vec![Inline::Bold(vec![
            t("日本語 "),
            Inline::Emoji("🐾".into())
        ])])]
    );
    // Underscore italics are not part of the grammar.
    assert_eq!(inlines("snake_case_name _x_"), [t("snake_case_name _x_")]);
}

#[test]
fn unclosed_delimiters_stay_literal() {
    for text in [
        "**open",
        "a * b",
        "`tick",
        "||bars",
        "[x](not a link)",
        "<@abc>",
        "<#abc>",
        "``````",
        "__",
    ] {
        let found = parse(text);
        match found.as_slice() {
            [Block::Paragraph(content)] => assert_eq!(content, &[t(text)], "{text}"),
            [Block::CodeBlock { .. }] if text == "``````" => {}
            other => panic!("{text}: {other:?}"),
        }
    }
}

#[test]
fn escapes_and_code_are_opaque() {
    assert_eq!(inlines(r"\*not\* \_x"), [t("*not* _x")]);
    assert_eq!(inlines(r"\# not a heading"), [t("# not a heading")]);
    assert_eq!(inlines(r"1\. not a list"), [t("1. not a list")]);
    assert_eq!(
        inlines("`**a** https://e.org <@1>`"),
        [Inline::Code("**a** https://e.org <@1>".into())]
    );
}

#[test]
fn mentions_emoji_and_timestamps_are_case_sensitive() {
    assert_eq!(
        inlines("<@1><@!2><@&3><#4>"),
        [
            Inline::UserMention("1".into()),
            Inline::UserMention("2".into()),
            Inline::RoleMention("3".into()),
            Inline::ChannelMention("4".into()),
        ]
    );
    assert_eq!(
        inlines("@here @everyone"),
        [Inline::Here, t(" "), Inline::Everyone]
    );
    assert_eq!(
        inlines("@Here @EVERYONE @hereish"),
        [t("@Here @EVERYONE @hereish")]
    );
    assert_eq!(
        inlines("<t:1700000000:R>"),
        [Inline::Timestamp {
            unix: 1_700_000_000,
            style: TimestampStyle::Relative
        }]
    );
    assert_eq!(
        inlines("<t:-1>"),
        [Inline::Timestamp {
            unix: -1,
            style: TimestampStyle::ShortDateTime
        }]
    );
    for literal in [
        "<T:1700000000:R>",
        "<t:1700000000:r>",
        "<t:1700000000:x>",
        "<t:abc:f>",
        "<t:1234567890123:f>",
        "<t:253402300800:f>",
        "<t:-62135596801:f>",
        "<A:party:123456789012345678>",
    ] {
        assert_eq!(inlines(literal), [t(literal)]);
    }
    let [Inline::CustomEmoji(emoji)] = &inlines("<a:party:123456789012345678>")[..] else {
        panic!()
    };
    assert!(emoji.animated && &*emoji.name == "party");
}

#[test]
fn links() {
    let found = inlines("see https://example.org/path, and HTTPS://EXAMPLE.ORG/UP).");
    let [
        Inline::Text(a),
        Inline::Link(first),
        Inline::Text(b),
        Inline::Link(second),
        Inline::Text(c),
    ] = &found[..]
    else {
        panic!("{found:?}")
    };
    assert_eq!(
        (a.as_str(), first.text.as_str(), b.as_str(), c.as_str()),
        ("see ", "https://example.org/path", ", and ", ").")
    );
    assert_eq!(second.url, "https://example.org/UP");
    assert!(!first.masked && first.discord.is_none());

    let [Inline::Link(masked)] = &inlines("[**Notes** 📎](https://discord.com/channels/1/2/3)")[..]
    else {
        panic!()
    };
    assert!(masked.masked);
    assert_eq!(masked.text, "**Notes** 📎");
    assert_eq!(
        masked.discord.as_ref().unwrap().message_id.as_deref(),
        Some("3")
    );

    for literal in [
        "file:///private",
        "https://somebody@example.org/",
        "[x](javascript:alert)",
        "[x](file:///c)",
    ] {
        assert_eq!(inlines(literal), [t(literal)], "{literal}");
    }
    let [Inline::Link(wiki)] = &inlines("https://en.wikipedia.org/wiki/A_(b)")[..] else {
        panic!()
    };
    assert!(wiki.text.ends_with("(b)"));
}

#[test]
fn spoilers_hide_everything_and_span_lines() {
    let found = inlines("||**bold** <@1>\nhttps://e.org||");
    let [Inline::Spoiler(inner)] = &found[..] else {
        panic!("{found:?}")
    };
    assert!(matches!(
        inner[..],
        [
            Inline::Bold(_),
            Inline::Text(_),
            Inline::UserMention(_),
            Inline::LineBreak,
            Inline::Link(_)
        ]
    ));
}

#[test]
fn blocks() {
    let found = parse("# One\n## Two\n### Three\n-# small\n#### four\ntext");
    assert_eq!(
        found,
        [
            Block::Heading {
                level: 1,
                content: vec![t("One")]
            },
            Block::Heading {
                level: 2,
                content: vec![t("Two")]
            },
            Block::Heading {
                level: 3,
                content: vec![t("Three")]
            },
            Block::Subtext(vec![t("small")]),
            Block::Paragraph(vec![t("#### four"), Inline::LineBreak, t("text")]),
        ]
    );
    assert_eq!(
        parse("a\r\n\r\nb"),
        [Block::Paragraph(vec![
            t("a"),
            Inline::LineBreak,
            Inline::LineBreak,
            t("b")
        ])]
    );
    assert_eq!(parse(""), []);
}

#[test]
fn quotes() {
    let p = |text: &str| Block::Paragraph(vec![t(text)]);
    assert_eq!(
        parse("> a\n> > b\n> c\nd"),
        [
            Block::Quote(vec![p("a"), Block::Quote(vec![p("b")]), p("c")]),
            p("d")
        ]
    );
    assert_eq!(
        parse("x\n>>> a\n- b\n\nc"),
        [
            p("x"),
            Block::Quote(vec![
                p("a"),
                Block::List(vec![ListItem {
                    depth: 0,
                    number: None,
                    style: LineStyle::Normal,
                    content: vec![t("b")]
                }]),
                Block::Paragraph(vec![Inline::LineBreak, t("c")]),
            ])
        ]
    );
    assert_eq!(parse(">no space"), [p(">no space")]);
}

#[test]
fn nested_lists() {
    let found = parse("- a\n  * **b**\n    12. c\n- # d");
    let [Block::List(items)] = &found[..] else {
        panic!("{found:?}")
    };
    let shape: Vec<_> = items.iter().map(|i| (i.depth, i.number, i.style)).collect();
    assert_eq!(
        shape,
        [
            (0, None, LineStyle::Normal),
            (1, None, LineStyle::Normal),
            (2, Some(12), LineStyle::Normal),
            (0, None, LineStyle::Heading(1))
        ]
    );
    assert_eq!(items[1].content, [Inline::Bold(vec![t("b")])]);
}

#[test]
fn code_blocks() {
    let code = |language: Option<&str>, code: &str| Block::CodeBlock {
        language: language.map(Into::into),
        code: code.into(),
    };
    assert_eq!(
        parse("```rust\nfn main() {}\n> not a quote\n```"),
        [code(Some("rust"), "fn main() {}\n> not a quote")]
    );
    assert_eq!(parse("```\nx\n```"), [code(None, "x")]);
    assert_eq!(parse("```two words\nx```"), [code(None, "two words\nx")]);
    assert_eq!(
        parse("before ```x``` after\nnext"),
        [
            Block::Paragraph(vec![t("before ")]),
            code(None, "x"),
            Block::Paragraph(vec![t(" after"), Inline::LineBreak, t("next")]),
        ]
    );
    let found = parse("- item ```x```");
    assert!(
        matches!(&found[..], [Block::List(_), Block::CodeBlock { .. }]),
        "{found:?}"
    );
    assert_eq!(
        inlines("||```secret```||"),
        [Inline::Spoiler(vec![Inline::Code("secret".into())])]
    );
}

#[test]
fn markdown_can_be_off() {
    let found = parse_with(
        "# **a** `b` @here ||c|| https://e.org",
        Options {
            markdown: false,
            blocks: true,
        },
    );
    let [Block::Paragraph(content)] = &found[..] else {
        panic!()
    };
    assert_eq!(content[0], t("# **a** `b` "));
    assert!(matches!(
        content[1..],
        [
            Inline::Here,
            Inline::Text(_),
            Inline::Spoiler(_),
            Inline::Text(_),
            Inline::Link(_)
        ]
    ));
    let flat = parse_with(
        "# a",
        Options {
            markdown: true,
            blocks: false,
        },
    );
    assert_eq!(flat, [Block::Paragraph(vec![t("# a")])]);
}

#[test]
fn large_emoji_detection() {
    assert!(only_emoji("💜🔥"));
    assert!(only_emoji(
        "<:party:123456789012345678> <a:party:123456789012345678>\n🏳️‍🌈"
    ));
    assert!(
        !only_emoji("hello 😀")
            && !only_emoji("<:party:not-an-id>")
            && !only_emoji("  ")
            && !only_emoji("")
    );
    assert!(only_emoji(&"😀".repeat(9)) && !only_emoji(&"😀".repeat(10)));
}

fn depth(blocks: &[Block]) -> usize {
    fn spans(content: &[Inline]) -> usize {
        content
            .iter()
            .map(|inline| match inline {
                Inline::Bold(c)
                | Inline::Italic(c)
                | Inline::Underline(c)
                | Inline::Strikethrough(c)
                | Inline::Spoiler(c) => 1 + spans(c),
                _ => 0,
            })
            .max()
            .unwrap_or(0)
    }
    blocks
        .iter()
        .map(|block| match block {
            Block::Quote(inner) => 1 + depth(inner),
            Block::Paragraph(c) | Block::Subtext(c) | Block::Heading { content: c, .. } => spans(c),
            Block::List(items) => items.iter().map(|i| spans(&i.content)).max().unwrap_or(0),
            Block::CodeBlock { .. } => 0,
        })
        .max()
        .unwrap_or(0)
}

/// Repeats that make a naive scanner quadratic or recursive. Run on a small
/// stack at Discord's limit and at fifty times it.
#[test]
fn hostile_input_is_fast_and_shallow() {
    const PATTERNS: &[&str] = &[
        "*",
        ">",
        "|",
        "[",
        "`",
        "_",
        "~",
        "<",
        "\\",
        "#",
        "-",
        "@",
        "> ",
        ">>> ",
        "- ",
        "**a",
        "*a ",
        "__a",
        "||a",
        "[a](",
        "[a](http://",
        "[[[](http://a",
        "http://",
        "http://a)",
        "http://a]",
        "<@",
        "<@1",
        "<t:1",
        "<:aa:",
        "```",
        "``",
        "||**__~~*",
        "> - # ",
        "👨\u{200d}",
        "1\u{fe0f}",
        "```a\n",
        "\n",
        "**|| ",
        "[](",
    ];
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            for pattern in PATTERNS {
                for length in [4000, 200_000] {
                    let text: String = pattern.chars().cycle().take(length).collect();
                    for text in [
                        text.clone(),
                        format!("[{text}](http://a)"),
                        format!("||{text}||"),
                        format!("**{text}**"),
                    ] {
                        let start = Instant::now();
                        let found = parse(&text);
                        let preview = safe_preview(&text);
                        let elapsed = start.elapsed();
                        assert!(
                            elapsed < Duration::from_secs(3),
                            "{pattern:?} x {length}: {elapsed:?}"
                        );
                        assert!(
                            depth(&found) <= (MAX_NESTING + u32::from(MAX_QUOTE_DEPTH)) as usize,
                            "{pattern:?}"
                        );
                        assert!(preview.len() <= text.len() * 3 + 32);
                        only_emoji(&text);
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Every boundary of mixed-width text must be safe to parse from and to.
#[test]
fn multibyte_text_never_splits_a_character() {
    let text = "**日本** <:ab:1> ||🐾|| [é](https://é.example/ü) `界` > ñ\n- 🏳️‍🌈 @here <t:1:R> ```x\né``` http://例え.jp/パス";
    let ends: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    for &start in &ends {
        for &end in ends.iter().filter(|&&end| end >= start) {
            let slice = &text[start..end];
            parse(slice);
            safe_preview(slice);
            aaacord_content::links::inline_gifs(&aaacord_types::Post::new(
                "1",
                "2",
                "a",
                slice,
                chrono::DateTime::UNIX_EPOCH,
            ));
            aaacord_content::compose::completion_at(text, start, false);
        }
    }
}

#[test]
fn previews_conceal_and_strip() {
    assert_eq!(safe_preview("a ||b|| c"), "Contains a spoiler");
    assert_eq!(
        safe_preview(
            "For <@123> · [Notes](https://example.org) **please read**\n`x` <a:wave:1> <@&2> <#3> ~~s~~ __u__ *i*"
        ),
        "For @user · Notes please read x :wave: @role #channel s u i"
    );
    assert_eq!(safe_preview("```\n code \n```"), "code");
    assert_eq!(safe_preview("a\r\nb"), "a b");
}
