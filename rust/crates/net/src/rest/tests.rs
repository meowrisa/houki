use super::*;
use crate::rate_limit::route_key;
use crate::test_support::{
    FakeHttp, FakeSockets, Reply, identity, ok, session, status, transports,
};
use crate::transport::Part;

const ROOM: &str = "87";

async fn history(s: &Session) -> Result<Vec<Value>, Error> {
    s.history(ROOM, None).await
}

#[tokio::test]
async fn construction_sends_nothing_and_checks_the_token() {
    let http = FakeHttp::always("{}");
    let sockets = FakeSockets::default();
    for bad in ["", "   ", "has space", "tök", "line\nbreak"] {
        assert!(Session::new(Secret::new(bad), transports(&http, &sockets), identity()).is_err());
    }
    let s = Session::new(
        Secret::new("  test-session  "),
        transports(&http, &sockets),
        identity(),
    )
    .unwrap();
    assert_eq!(s.token().expose(), "test-session");
    assert!(!format!("{s:?} {:?}", s.token()).contains("test-session"));
    assert_eq!((http.calls(), sockets.connects().len()), (0, 0));
    s.prime().await;
    assert_eq!(http.calls(), 2);
    assert!(
        http.sent()
            .iter()
            .all(|r| r.header("Authorization").is_none())
    );
}

#[tokio::test]
async fn request_matrix_headers() {
    let http = FakeHttp::always("{}");
    let s = session(&http);
    s.user("1").await.unwrap();
    s.post("channels/87/messages", &serde_json::json!({"a": 1}))
        .await
        .unwrap();
    s.edit(ROOM, "251", "edited").await.unwrap();
    s.react(ROOM, "251", "👍", true).await.unwrap();
    s.delete(ROOM, "251").await.unwrap();
    let sent = http.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    assert_eq!(
        methods,
        [
            Method::Get,
            Method::Post,
            Method::Patch,
            Method::Put,
            Method::Delete
        ]
    );
    for request in &sent {
        assert!(request.url.starts_with("https://discord.com/api/v9/"));
        assert!(!request.url.contains("/science"));
        assert_eq!(request.header("Authorization"), Some("test-session"));
        assert_eq!(request.header("Accept"), Some("*/*"));
        assert!(request.header("X-Super-Properties").is_some());
        assert!(request.header("X-Fingerprint").is_none() && request.header("Cookie").is_none());
        let non_get = request.method != Method::Get;
        assert_eq!(
            request.header("Origin"),
            non_get.then_some("https://discord.com")
        );
        assert_eq!(
            request.header("Referer"),
            non_get.then_some("https://discord.com/channels/@me")
        );
        assert!(
            !format!(
                "{request:?}",
                request = HttpRequest {
                    method: request.method,
                    url: request.url.clone(),
                    headers: request.headers.clone(),
                    body: Body::Empty
                }
            )
            .contains("test-session")
        );
    }
    s.identity().set_fingerprint("fp-rest");
    s.user("1").await.unwrap();
    assert_eq!(http.last().header("X-Fingerprint"), Some("fp-rest"));
}

#[tokio::test]
async fn path_guard() {
    let http = FakeHttp::always("{}");
    let s = session(&http);
    for bad in [
        "",
        "/users/@me",
        "https://example.invalid/x",
        "users/../x",
        "users/%2E%2e/x",
        "a\\b",
        "a#b",
    ] {
        assert_eq!(
            s.get(bad).await,
            Err(Error::Invalid("Unexpected Discord endpoint.")),
            "{bad}"
        );
    }
    assert_eq!(http.calls(), 0);
}

#[test]
fn route_keys_keep_major_parameters() {
    assert_eq!(
        route_key("GET", "channels/87/messages?limit=60"),
        "GET channels/87/messages"
    );
    assert_eq!(
        route_key("DELETE", "channels/87/messages/251"),
        "DELETE channels/87/messages/:id"
    );
    assert_eq!(
        route_key("GET", "guilds/22/channels"),
        "GET guilds/22/channels"
    );
    assert_eq!(
        route_key("GET", "users/123/profile"),
        "GET users/:id/profile"
    );
    assert_eq!(route_key("POST", "invites/abc123"), "POST invites/:code");
}

/// A 429 cools the route down until the stated time, then lets it through again.
#[tokio::test(start_paused = true)]
async fn rate_limit_sources_and_recovery() {
    type Case = (&'static [(&'static str, &'static str)], &'static str, f64);
    let cases: [Case; 5] = [
        (
            &[
                ("Retry-After", "2"),
                ("X-RateLimit-Reset-After", "2"),
                ("X-RateLimit-Scope", "user"),
            ],
            r#"{"retry_after":1.5,"global":false}"#,
            1.5,
        ),
        (&[("X-RateLimit-Reset-After", "30")], "{}", 30.0),
        (&[("Retry-After", "7")], "not json", 7.0),
        (
            &[("Retry-After", "7.5"), ("X-RateLimit-Reset-After", "90000")],
            r#"{"retry_after":-1}"#,
            10.0,
        ),
        (&[("Retry-After", "99999999999")], "", 86_400.0),
    ];
    for (headers, body, expected) in cases {
        let http = FakeHttp::new(move |_, n| {
            if n > 0 {
                return ok("[]");
            }
            headers
                .iter()
                .fold(status(429, body), |reply, (k, v)| reply.with(k, v))
        });
        let s = session(&http);
        let wait = Duration::from_secs_f64(expected);
        assert_eq!(
            history(&s).await,
            Err(Error::RateLimited {
                retry_after: wait,
                local: false
            }),
            "{expected}"
        );
        assert!(matches!(
            history(&s).await,
            Err(Error::RateLimited { local: true, .. })
        ));
        assert_eq!(http.calls(), 1);
        assert!(!s.ended() && s.rejection().is_none());
        tokio::time::advance(wait + Duration::from_millis(5)).await;
        assert_eq!(history(&s).await, Ok(vec![]));
        assert_eq!(http.calls(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn retry_after_date() {
    let date = (chrono::Utc::now() + chrono::Duration::seconds(30))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let http = FakeHttp::new(move |_, _| status(429, "{}").with("Retry-After", &date));
    let s = session(&http);
    let Err(Error::RateLimited { retry_after, .. }) = history(&s).await else {
        panic!("expected 429")
    };
    assert!(
        (25..=31).contains(&retry_after.as_secs()),
        "{retry_after:?}"
    );
    assert!(history(&s).await.is_err());
    assert_eq!(http.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn exhausted_bucket_blocks_before_the_429() {
    let http = FakeHttp::new(|_, _| {
        ok("[]")
            .with("X-RateLimit-Remaining", "0")
            .with("X-RateLimit-Reset-After", "30")
    });
    let s = session(&http);
    history(&s).await.unwrap();
    assert!(matches!(
        history(&s).await,
        Err(Error::RateLimited { local: true, .. })
    ));
    assert_eq!(http.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn shared_bucket_keeps_the_later_deadline() {
    let http = FakeHttp::new(|_, n| {
        status(429, "{}")
            .with("X-RateLimit-Bucket", "shared-bucket")
            .with("X-RateLimit-Reset-After", if n == 0 { "30" } else { "1" })
    });
    let s = session(&http);
    assert!(history(&s).await.is_err());
    assert!(
        s.send(ROOM, None, &crate::api::Draft::new("hello"))
            .await
            .is_err()
    );
    assert_eq!(http.calls(), 2);
    assert!(s.rate_limits().bucket_remaining("shared-bucket").unwrap() > Duration::from_secs(20));
    // The second route is in the same bucket, so it waits as long as the first.
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(matches!(
        s.send(ROOM, None, &crate::api::Draft::new("hello")).await,
        Err(Error::RateLimited { local: true, .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn global_limit_blocks_every_route() {
    for (name, value, body) in [
        ("X-RateLimit-Global", "true", "{}"),
        ("X-RateLimit-Scope", "global", "{}"),
        ("X-Other", "1", r#"{"global":true}"#),
    ] {
        let http = FakeHttp::new(move |_, _| status(429, body).with(name, value));
        let s = session(&http);
        assert!(history(&s).await.is_err());
        assert!(
            matches!(
                s.user("1").await,
                Err(Error::RateLimited { local: true, .. })
            ),
            "{name}"
        );
        assert_eq!(http.calls(), 1);
    }
}

#[tokio::test]
async fn cooldown_maps_are_bounded() {
    let mut limits = RateLimits::default();
    for i in 0..2000 {
        limits.block(
            &format!("GET route/{i}"),
            Duration::from_secs(60),
            Some(&format!("bucket-{i}")),
        );
    }
    let (blocked, buckets) = limits.sizes();
    assert!(blocked <= 256 && buckets <= 256, "{blocked} {buckets}");
    assert!(limits.remaining("GET route/1999").is_some());
}

#[tokio::test]
async fn terminal_responses_end_the_session() {
    use Rejection::{Restricted, SessionExpired, Verification};
    let cases = [
        (
            403,
            r#"{"code":50178,"message":"Verification required"}"#,
            Verification,
        ),
        (400, r#"{"code":50178}"#, Verification),
        (403, r#"{"code":40002}"#, Verification),
        (
            403,
            r#"{"captcha_key":["required"],"captcha_sitekey":"x"}"#,
            Verification,
        ),
        (400, r#"{"captcha_key":["required"]}"#, Verification),
        (400, r#"{"captcha_sitekey":"fixture"}"#, Verification),
        (403, r#"{"captcha_rqdata":"x"}"#, Verification),
        (403, r#"{"captcha_session_id":null}"#, Verification),
        (
            403,
            r#"{"code":20013,"message":"Account disabled"}"#,
            Restricted,
        ),
        (400, r#"{"code":20013}"#, Restricted),
        (403, r#"{"suspended_user_token":"fixture"}"#, Restricted),
        (400, r#"{"suspended_user_token":"fixture"}"#, Restricted),
        (401, r#"{"message":"401: Unauthorized"}"#, SessionExpired),
    ];
    for (code, body, expected) in cases {
        let http = FakeHttp::new(move |_, _| status(code, body));
        let s = session(&http);
        let error = s.typing(ROOM).await.unwrap_err();
        assert_eq!(error, Error::SessionRejected(expected), "{body}");
        assert!(!error.may_have_been_delivered());
        assert!(s.ended() && s.rejection() == Some(expected));
        assert_eq!(s.typing(ROOM).await, Err(Error::Ended));
        assert_eq!(http.calls(), 1);
    }
}

#[tokio::test]
async fn rejection_cancels_requests_in_flight() {
    let http = FakeHttp::new(|r, _| {
        if r.path().ends_with("/typing") {
            status(401, "")
        } else {
            Reply::Hang
        }
    });
    let s = session(&http);
    let (pending, rejected) = tokio::join!(history(&s), async {
        tokio::task::yield_now().await;
        s.typing(ROOM).await
    });
    assert_eq!(
        rejected,
        Err(Error::SessionRejected(Rejection::SessionExpired))
    );
    assert_eq!(pending, Err(Error::Uncertain(Uncertain::Closed)));
}

#[tokio::test]
async fn permission_denial_keeps_the_session() {
    let http = FakeHttp::new(|r, _| {
        if r.path().ends_with("/typing") {
            status(403, r#"{"code":50001,"message":"Missing Access"}"#)
        } else {
            ok("[]")
        }
    });
    let s = session(&http);
    let error = s.typing(ROOM).await.unwrap_err();
    assert_eq!(
        error,
        Error::Rejected {
            status: 403,
            code: Some(50001)
        }
    );
    assert_eq!(error.to_string(), "You don’t have access.");
    assert!(!s.ended() && s.rejection().is_none());
    assert_eq!(history(&s).await, Ok(vec![]));
    for body in ["", "<html>blocked</html>"] {
        let http = FakeHttp::new(move |_, _| status(403, body));
        let s = session(&http);
        assert_eq!(
            s.typing(ROOM).await,
            Err(Error::Rejected {
                status: 403,
                code: None
            })
        );
        assert!(!s.ended());
    }
}

/// Only a definite 4xx is a rejection; everything ambiguous stays uncertain and unrepeated.
#[tokio::test(start_paused = true)]
async fn delivery_classification() {
    for code in [400, 403, 404, 413] {
        let http = FakeHttp::new(move |_, _| status(code, ""));
        let error = history(&session(&http)).await.unwrap_err();
        assert!(!error.may_have_been_delivered(), "{code}");
        assert_eq!(error.status(), Some(code));
    }
    for code in [302, 408, 500, 502] {
        let http = FakeHttp::new(move |_, _| status(code, ""));
        let s = session(&http);
        let error = history(&s).await.unwrap_err();
        assert_eq!(error, Error::Uncertain(Uncertain::Status(code)));
        assert!(error.may_have_been_delivered() && !s.ended());
        assert_eq!(http.calls(), 1);
    }
    let broken = [
        (TransportError::Timeout, Uncertain::Timeout),
        (TransportError::Io, Uncertain::Network),
        (TransportError::Connect, Uncertain::Network),
        (TransportError::TooLarge, Uncertain::BadResponse),
    ];
    for (transport, expected) in broken {
        let http = FakeHttp::new(move |_, _| Reply::Error(transport));
        let s = session(&http);
        assert_eq!(history(&s).await, Err(Error::Uncertain(expected)));
        assert!(!s.ended());
        assert_eq!(http.calls(), 1);
    }
    let http = FakeHttp::always("{not json");
    assert_eq!(
        session(&http).user("1").await,
        Err(Error::Uncertain(Uncertain::BadResponse))
    );
    let huge = FakeHttp::new(|_, _| {
        Reply::Response(HttpResponse {
            status: 200,
            body: vec![b' '; MAX_RESPONSE + 1],
            ..Default::default()
        })
    });
    assert_eq!(
        session(&huge).user("1").await,
        Err(Error::Uncertain(Uncertain::BadResponse))
    );
    let empty = FakeHttp::new(|_, _| status(204, ""));
    assert_eq!(session(&empty).user("1").await, Ok(Value::Null));
}

#[tokio::test(start_paused = true)]
async fn deadline_is_20_s_except_for_uploads() {
    let http = FakeHttp::new(|_, _| Reply::Hang);
    let s = session(&http);
    let started = tokio::time::Instant::now();
    assert_eq!(history(&s).await, Err(Error::Uncertain(Uncertain::Timeout)));
    assert_eq!(started.elapsed().as_secs(), 20);

    let slow = FakeHttp::new(|_, _| Reply::After(Duration::from_secs(60), Box::new(ok("{}"))));
    let part = Part {
        name: "payload_json".into(),
        file_name: None,
        content_type: "application/json",
        data: b"{}".to_vec(),
    };
    let upload = session(&slow)
        .request(
            Method::Post,
            "channels/87/messages",
            Body::Multipart(vec![part]),
        )
        .await;
    assert!(upload.is_ok());

    let started = tokio::time::Instant::now();
    let stuck = session(&FakeHttp::new(|_, _| Reply::Hang));
    let mut draft = crate::api::Draft::new("x");
    draft
        .uploads
        .push(crate::api::Upload::bytes("a.txt", vec![1]).unwrap());
    assert_eq!(
        stuck.send(ROOM, None, &draft).await,
        Err(Error::Uncertain(Uncertain::Timeout))
    );
    assert_eq!(started.elapsed().as_secs(), 120);
}

#[tokio::test]
async fn close_cancels_in_flight_and_blocks_new_requests() {
    let http = FakeHttp::new(|_, _| Reply::Hang);
    let s = session(&http);
    let (result, ()) = tokio::join!(history(&s), async {
        tokio::task::yield_now().await;
        s.close();
    });
    assert_eq!(result, Err(Error::Uncertain(Uncertain::Closed)));
    assert_eq!(history(&s).await, Err(Error::Ended));
    assert_eq!(http.calls(), 1);
}
