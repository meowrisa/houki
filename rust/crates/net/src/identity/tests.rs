use super::*;
use crate::test_support::{FakeHttp, Reply, identity, ok, status};
use serde_json::{Value, json};

fn has(headers: &Headers, expected: &[(&str, &str)]) {
    for (name, value) in expected {
        assert_eq!(headers.get(name), Some(*value), "{name}");
    }
}

fn decoded(value: &str) -> Value {
    serde_json::from_slice(&STANDARD.decode(value).unwrap()).unwrap()
}

fn hints(headers: &Headers) {
    has(
        headers,
        &[
            ("Sec-CH-UA", SEC_CH_UA),
            ("Sec-CH-UA-Mobile", "?0"),
            ("Sec-CH-UA-Platform", "\"Windows\""),
            ("User-Agent", BROWSER_USER_AGENT),
        ],
    );
    assert!(!headers.contains("Authorization") && !headers.contains("Cookie"));
}

fn names(headers: &Headers) -> Vec<String> {
    let mut names: Vec<String> = headers
        .iter()
        .map(|(n, _)| n.to_ascii_lowercase())
        .collect();
    names.sort();
    names
}

fn sorted(list: &[&str]) -> Vec<String> {
    let mut list: Vec<String> = list.iter().map(|n| n.to_ascii_lowercase()).collect();
    list.sort();
    list
}

const BROWSER: [&str; 8] = [
    "User-Agent",
    "Sec-CH-UA",
    "Sec-CH-UA-Mobile",
    "Sec-CH-UA-Platform",
    "Accept-Language",
    "X-Debug-Options",
    "X-Discord-Locale",
    "X-Discord-Timezone",
];
const FETCH: [&str; 3] = ["Sec-Fetch-Dest", "Sec-Fetch-Mode", "Sec-Fetch-Site"];

/// Exactly the C# header sets: nothing missing and nothing added.
#[test]
fn header_sets_match_the_csharp_client() {
    let id = identity();
    let browser = id.browser_headers();
    hints(&browser);
    has(
        &browser,
        &[
            ("Accept-Language", "en-US,en;q=0.9"),
            ("X-Debug-Options", "bugReporterEnabled"),
            ("X-Discord-Locale", "en-US"),
            ("X-Discord-Timezone", "Etc/UTC"),
        ],
    );
    assert_eq!(names(&browser), sorted(&BROWSER));

    let get = id.rest_headers(false);
    hints(&get);
    has(
        &get,
        &[
            ("Accept", "*/*"),
            ("Priority", "u=1, i"),
            ("Sec-Fetch-Dest", "empty"),
            ("Sec-Fetch-Mode", "cors"),
            ("Sec-Fetch-Site", "same-origin"),
        ],
    );
    assert_eq!(
        names(&get),
        sorted(
            &[
                &BROWSER[..],
                &FETCH,
                &["Accept", "Priority", "X-Super-Properties"]
            ]
            .concat()
        )
    );

    let post = id.rest_headers(true);
    has(&post, &[("Origin", ORIGIN), ("Referer", CHANNELS_REFERER)]);
    assert_eq!(post.len(), get.len() + 2);

    let auth = id.auth_headers(Some("fp-contract"));
    has(
        &auth,
        &[
            ("Accept", "application/json"),
            ("Priority", "u=1, i"),
            ("Origin", ORIGIN),
            ("Referer", LOGIN_REFERER),
            ("X-Fingerprint", "fp-contract"),
        ],
    );
    assert_eq!(
        names(&auth),
        sorted(
            &[
                &BROWSER[..],
                &FETCH,
                &[
                    "Accept",
                    "Priority",
                    "Origin",
                    "Referer",
                    "X-Super-Properties",
                    "X-Fingerprint"
                ]
            ]
            .concat()
        )
    );
    assert!(!id.auth_headers(Some("")).contains("X-Fingerprint"));

    let cdn = id.cdn_headers();
    hints(&cdn);
    has(
        &cdn,
        &[
            ("Accept", CDN_ACCEPT),
            ("Referer", CDN_REFERER),
            ("Sec-Fetch-Dest", "image"),
            ("Sec-Fetch-Mode", "no-cors"),
            ("Sec-Fetch-Site", "cross-site"),
        ],
    );
    assert_eq!(cdn.len(), 10);

    let document = id.document_headers();
    hints(&document);
    has(
        &document,
        &[
            ("Accept", DOCUMENT_ACCEPT),
            ("Sec-Fetch-Dest", "document"),
            ("Sec-Fetch-Mode", "navigate"),
            ("Sec-Fetch-Site", "none"),
            ("Sec-Fetch-User", "?1"),
            ("Upgrade-Insecure-Requests", "1"),
        ],
    );
    assert_eq!(document.len(), 11);

    let script = id.script_headers();
    hints(&script);
    has(
        &script,
        &[
            ("Referer", APP_REFERER),
            ("Accept", "*/*"),
            ("Sec-Fetch-Dest", "script"),
            ("Sec-Fetch-Mode", "no-cors"),
            ("Sec-Fetch-Site", "same-origin"),
        ],
    );
    assert_eq!(script.len(), 10);

    let socket = id.socket_headers();
    hints(&socket);
    has(
        &socket,
        &[
            ("Origin", ORIGIN),
            ("Accept-Language", "en-US,en;q=0.9"),
            ("Cache-Control", "no-cache"),
            ("Pragma", "no-cache"),
        ],
    );
    assert_eq!(socket.len(), 8);
}

#[test]
fn property_object() {
    let id = identity();
    let value = serde_json::to_value(id.properties()).unwrap();
    let mut expected = json!({
        "os": "Windows", "browser": "Chrome", "device": "", "system_locale": "en-US", "has_client_mods": false,
        "browser_user_agent": BROWSER_USER_AGENT, "browser_version": "158.0.0.0", "os_version": "10",
        "referrer": "", "referring_domain": "", "referrer_current": "", "referring_domain_current": "",
        "release_channel": "stable", "client_build_number": 600_539, "client_event_source": null,
        "client_app_state": "focused",
    });
    expected["client_launch_id"] = value["client_launch_id"].clone();
    expected["launch_signature"] = value["launch_signature"].clone();
    assert_eq!(value, expected);
    assert!(
        BROWSER_USER_AGENT.starts_with("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
            && BROWSER_USER_AGENT.contains("Chrome/158.0.0.0")
    );
    assert_eq!(value["client_launch_id"].as_str().unwrap().len(), 36);
    // Field order in the encoded form follows the C# object.
    let text = String::from_utf8(STANDARD.decode(&*id.super_properties()).unwrap()).unwrap();
    assert!(text.starts_with(r#"{"os":"Windows","browser":"Chrome","device":"","system_locale":"en-US","has_client_mods":false"#));
}

#[test]
fn launch_signature_clears_the_masked_bits() {
    const MASK: [u8; 16] = [
        0xff, 0x7f, 0xef, 0xef, 0xf7, 0xef, 0xf7, 0xff, 0xdf, 0x7e, 0xff, 0xbf, 0xfe, 0xff, 0xf7,
        0xff,
    ];
    for _ in 0..50 {
        let bytes = uuid::Uuid::parse_str(&launch_signature())
            .unwrap()
            .to_bytes_le();
        assert!(bytes.iter().zip(MASK).all(|(b, m)| b & !m == 0));
    }
}

#[test]
fn accept_language_weights() {
    assert_eq!(
        accept_language("de-DE"),
        "de-DE,de;q=0.9,en-US;q=0.8,en;q=0.7"
    );
    assert_eq!(accept_language("en"), "en,en-US;q=0.9");
    assert_eq!(usable_locale(Some("de_DE".into())), "de-DE");
    assert_eq!(usable_locale(Some("C".into())), "en-US");
    assert_eq!(usable_locale(Some("iv-IV".into())), "en-US");
    assert_eq!(usable_locale(None), "en-US");
}

#[test]
fn super_properties_are_cached_per_focus_and_build() {
    let id = identity();
    let first = id.super_properties();
    assert!(Arc::ptr_eq(&first, &id.super_properties()));
    id.set_focused(false);
    let unfocused = id.super_properties();
    assert_eq!(decoded(&unfocused)["client_app_state"], "unfocused");
    id.set_focused(true);
    id.set_build_number(654_321);
    let rebuilt = id.super_properties();
    assert_eq!(decoded(&rebuilt)["client_build_number"], 654_321);
    assert!(Arc::ptr_eq(&rebuilt, &id.super_properties()));
}

#[test]
fn build_number_parsing() {
    assert_eq!(
        parse_build_number(r#"<script>buildNumber":"634304"</script>"#),
        Some(634_304)
    );
    assert_eq!(
        parse_build_number(r#"BUILD_NUMBER: "123456" "#),
        Some(123_456)
    );
    assert_eq!(parse_build_number(r#"buildNumber":"12""#), None);
    assert_eq!(parse_build_number("buildNumber=12345678"), None);
    assert_eq!(
        sentry_script(r#"<script src="/assets/sentry.abc123.js"></script>"#),
        Some("/assets/sentry.abc123.js")
    );
    assert_eq!(
        sentry_script("<script src=\"/assets/app.js\"></script>"),
        None
    );
}

#[tokio::test(start_paused = true)]
async fn build_refresh_follows_the_sentry_script() {
    let http = FakeHttp::new(|request, _| {
        if request.url == APP_URL {
            ok(r#"<script src="/assets/sentry.abc123.js"></script>"#)
        } else {
            ok(r#"<script>buildNumber":"765432"</script>"#)
        }
    });
    let id = identity();
    id.refresh_build_number(Arc::new(http.clone())).await;
    assert_eq!(id.build_number(), 765_432);
    let sent = http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (sent[0].method, sent[0].url.as_str()),
        (Method::Get, APP_URL)
    );
    assert_eq!(sent[0].headers, id.document_headers());
    assert_eq!(sent[1].url, "https://discord.com/assets/sentry.abc123.js");
    assert_eq!(sent[1].headers, id.script_headers());
}

#[tokio::test(start_paused = true)]
async fn build_number_wait_is_bounded_and_refreshes_are_shared() {
    let http = FakeHttp::new(|_, _| {
        Reply::After(
            Duration::from_secs(3),
            Box::new(ok(r#"buildNumber":"777777""#)),
        )
    });
    let id = identity();
    let started = tokio::time::Instant::now();
    id.ensure_build_number(Arc::new(http.clone()), Duration::from_millis(120))
        .await;
    assert!(started.elapsed() < Duration::from_millis(200));
    assert_eq!(id.build_number(), FALLBACK_BUILD_NUMBER);
    id.refresh_build_number(Arc::new(http.clone())).await;
    assert_eq!((id.build_number(), http.calls()), (777_777, 1));
    // A finished refresh does not block the next one.
    id.refresh_build_number(Arc::new(http.clone())).await;
    assert_eq!(http.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn failed_or_hung_refresh_keeps_the_fallback() {
    for reply in [500u16, 0] {
        let http = FakeHttp::new(move |_, _| {
            if reply == 0 {
                Reply::Hang
            } else {
                status(reply, "buildNumber:654321")
            }
        });
        let id = identity();
        id.refresh_build_number(Arc::new(http)).await;
        assert_eq!(id.build_number(), FALLBACK_BUILD_NUMBER);
    }
}

#[tokio::test(start_paused = true)]
async fn fingerprint_failure_is_not_cached() {
    let http = FakeHttp::new(|_, n| {
        if n == 0 {
            status(503, "")
        } else {
            ok(r#"{"fingerprint":"fp-contract"}"#)
        }
    });
    let id = identity();
    assert_eq!(id.ensure_fingerprint(&http).await, "");
    assert_eq!(id.fingerprint(), "");
    assert_eq!(id.ensure_fingerprint(&http).await, "fp-contract");
    assert_eq!(id.ensure_fingerprint(&http).await, "fp-contract");
    assert_eq!(http.calls(), 2);
    let probe = http.last();
    assert_eq!(
        (probe.method, probe.url.as_str()),
        (Method::Get, EXPERIMENTS_URL)
    );
    assert!(probe.header("X-Fingerprint").is_none() && probe.header("Authorization").is_none());
    assert_eq!(probe.header("Accept"), Some("application/json"));
    assert_eq!(
        id.rest_headers(false).get("X-Fingerprint"),
        Some("fp-contract")
    );
    id.reset_fingerprint();
    id.set_fingerprint("");
    assert_eq!(id.fingerprint(), "");
}
