use super::*;
use crate::test_support::{FakeHttp, Reply, identity, ok, status};

fn auth(http: &FakeHttp) -> EmailAuth {
    let mut auth = EmailAuth::new(
        Arc::new(http.clone()),
        identity(),
        Arc::new(Cooldowns::new()),
    );
    auth.set_refresh_build_number(false);
    auth
}

fn password() -> Secret {
    Secret::new("correct-horse")
}

/// Answers the fingerprint probe and counts only real attempts.
fn server(reply: impl Fn(&Value, usize) -> Reply + Send + Sync + 'static) -> FakeHttp {
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    FakeHttp::new(move |request, _| {
        if request.path() == "/api/v9/experiments" {
            return ok(r#"{"fingerprint":"fp-safety"}"#);
        }
        reply(
            &request.json(),
            attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        )
    })
}

fn posts(http: &FakeHttp) -> usize {
    http.sent()
        .iter()
        .filter(|r| r.method == Method::Post)
        .count()
}

#[tokio::test(start_paused = true)]
async fn login_headers_and_payload() {
    let http = FakeHttp::new(|r, n| {
        if r.path() == "/api/v9/experiments" {
            if n == 0 {
                status(503, "")
            } else {
                ok(r#"{"fingerprint":"fp-email"}"#)
            }
        } else {
            ok(r#"{"user_id":"1","token":"email-fixture"}"#)
        }
    });
    let identity = identity();
    let mut auth = EmailAuth::new(
        Arc::new(http.clone()),
        identity.clone(),
        Arc::new(Cooldowns::new()),
    );
    auth.set_refresh_build_number(false);
    assert_eq!(http.calls(), 0);
    let result = auth
        .login("  mika@example.org ", &password())
        .await
        .unwrap();
    let AuthResult::SignedIn(token) = result else {
        panic!("not signed in")
    };
    assert_eq!(token.expose(), "email-fixture");

    let sent = http.sent();
    assert_eq!(
        (sent[0].method, sent[0].url.as_str()),
        (Method::Get, EXPERIMENTS_URL)
    );
    assert!(sent[0].header("X-Fingerprint").is_none());
    let login = &sent[1];
    assert_eq!(login.url, "https://discord.com/api/v9/auth/login");
    assert_eq!(login.headers, identity.auth_headers(Some("")));
    assert!(login.header("Authorization").is_none() && login.header("Cookie").is_none());
    assert_eq!(
        login.json(),
        serde_json::json!({"login": "mika@example.org", "password": "correct-horse", "undelete": false})
    );

    auth.login("mika@example.org", &password()).await.unwrap();
    assert_eq!(http.last().header("X-Fingerprint"), Some("fp-email"));
    assert_eq!(identity.fingerprint(), "fp-email");
}

#[tokio::test(start_paused = true)]
async fn local_validation_sends_nothing() {
    let http = FakeHttp::always("{}");
    let auth = auth(&http);
    assert!(auth.login("", &password()).await.is_err());
    assert!(auth.login(&"x".repeat(257), &password()).await.is_err());
    assert!(auth.login("a@b.c", &Secret::new("short")).await.is_err());
    assert!(
        auth.login("a@b.c", &Secret::new("x".repeat(73)))
            .await
            .is_err()
    );
    assert!(
        auth.verify_mfa(MfaMethod::Totp, &Secret::default(), "", "1")
            .await
            .is_err()
    );
    assert!(
        auth.verify_mfa(MfaMethod::Totp, &Secret::new("t"), "", "  ")
            .await
            .is_err()
    );
    assert!(auth.send_sms(&Secret::default()).await.is_err());
    assert_eq!(http.calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn mfa_flow() {
    let http = server(|body, _| {
        if body.get("password").is_some() {
            ok(
                r#"{"mfa":true,"ticket":"ticket-fixture","login_instance_id":"inst","totp":true,"sms":true,"backup":false,"webauthn":"{}"}"#,
            )
        } else if body.get("code").is_some() {
            ok(r#"{"token":"mfa-fixture"}"#)
        } else {
            ok(r#"{"phone":"+*******12"}"#)
        }
    });
    let auth = auth(&http);
    let AuthResult::Mfa {
        ticket,
        login_instance_id,
        methods,
    } = auth.login("a@b.c", &password()).await.unwrap()
    else {
        panic!("no MFA")
    };
    assert_eq!(
        methods,
        AuthMethods {
            totp: true,
            sms: true,
            backup: false,
            webauthn: true
        }
    );
    assert_eq!(
        (ticket.expose(), login_instance_id.as_str()),
        ("ticket-fixture", "inst")
    );
    assert!(!format!("{ticket:?}").contains("fixture"));
    assert_eq!(auth.send_sms(&ticket).await.unwrap(), "+*******12");
    assert_eq!(http.last().path(), "/api/v9/auth/mfa/sms/send");
    for (method, path) in [
        (MfaMethod::Sms, "sms"),
        (MfaMethod::Backup, "backup"),
        (MfaMethod::Totp, "totp"),
    ] {
        let done = auth
            .verify_mfa(method, &ticket, &login_instance_id, " 123456 ")
            .await
            .unwrap();
        assert!(matches!(done, AuthResult::SignedIn(_)));
        assert!(!format!("{done:?}").contains("mfa-fixture"));
        assert_eq!(http.last().path(), format!("/api/v9/auth/mfa/{path}"));
        assert_eq!(
            http.last().json(),
            serde_json::json!({"ticket": "ticket-fixture", "code": "123456", "login_instance_id": "inst"})
        );
    }
}

#[tokio::test(start_paused = true)]
async fn rate_limit_cooldown_holds_then_expires_and_doubles() {
    let http = server(|_, n| {
        if n == 1 {
            ok(r#"{"token":"rate-token"}"#)
        } else {
            status(429, r#"{"retry_after":5}"#)
        }
    });
    let auth = auth(&http);
    let secret = password();
    let attempt = || auth.login("rate@example.org", &secret);
    let error = attempt().await.unwrap_err();
    assert!(error.rate_limited && error.message.contains("Too many sign-in attempts"));
    for wait in [0, 4] {
        tokio::time::advance(Duration::from_secs(wait)).await;
        let held = attempt().await.unwrap_err();
        assert!(
            held.rate_limited && held.message.contains("Retry in"),
            "{held}"
        );
        assert_eq!(posts(&http), 1);
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    attempt().await.unwrap();
    assert_eq!(posts(&http), 2);

    // Success cleared the strikes. Two 429s in a row then double the wait.
    assert!(attempt().await.is_err());
    tokio::time::advance(Duration::from_secs(6)).await;
    assert!(attempt().await.is_err());
    assert_eq!(posts(&http), 4);
    tokio::time::advance(Duration::from_secs(9)).await;
    assert!(attempt().await.is_err());
    assert_eq!(posts(&http), 4);
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(attempt().await.is_err());
    assert_eq!(posts(&http), 5);
}

#[tokio::test(start_paused = true)]
async fn challenges_stop_and_cool_down_per_login() {
    for (code, body) in [
        (400, r#"{"captcha_key":["required"],"captcha_sitekey":"x"}"#),
        (200, r#"{"captcha_key":["required"]}"#),
        (403, r#"{"code":40002}"#),
    ] {
        let http = server(move |sent, _| {
            if sent["login"] == "other@example.org" {
                ok(r#"{"token":"other"}"#)
            } else {
                status(code, body)
            }
        });
        let auth = auth(&http);
        let secret = password();
        let attempt = |login: &'static str| auth.login(login, &secret);
        let error = attempt("challenge@example.org").await.unwrap_err();
        assert!(error.captcha && error.message.contains("verification challenge"));
        assert!(attempt("Challenge@Example.org").await.unwrap_err().captcha);
        assert_eq!(posts(&http), 1);
        assert!(attempt("other@example.org").await.is_ok());
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(attempt("challenge@example.org").await.unwrap_err().captcha);
        assert_eq!(posts(&http), 3);
    }
}

#[tokio::test(start_paused = true)]
async fn mfa_cooldown_is_per_ticket() {
    let http = server(|_, _| status(429, r#"{"retry_after":5}"#));
    let auth = auth(&http);
    let ticket = Secret::new("ticket-cooldown");
    for _ in 0..2 {
        assert!(
            auth.verify_mfa(MfaMethod::Totp, &ticket, "", "123456")
                .await
                .unwrap_err()
                .rate_limited
        );
    }
    assert!(auth.send_sms(&ticket).await.unwrap_err().rate_limited);
    assert_eq!(posts(&http), 1);
}

#[tokio::test(start_paused = true)]
async fn failure_messages() {
    let cases = [
        (403, r#"{"suspended_user_token":"x"}"#, "suspended"),
        (400, r#"{"code":20013}"#, "disabled"),
        (400, r#"{"code":20011}"#, "marked for deletion"),
        (400, r#"{"code":"70007"}"#, "phone verification"),
        (400, r#"{"errors":{}}"#, "Check your email"),
        (401, "", "Check your email"),
        (403, "<html>", "blocked this sign-in"),
        (500, "", "sign-in failed"),
        (200, "[]", "unexpected sign-in response"),
        (200, "{}", "didn’t return a session"),
    ];
    for (code, body, expected) in cases {
        let http = server(move |_, _| status(code, body));
        let auth = auth(&http);
        let error = auth.login("a@b.c", &password()).await.unwrap_err();
        assert!(error.message.contains(expected), "{code} {body}: {error}");
        assert_eq!(error.suspended, expected == "suspended");
        // Ordinary failures impose no cooldown.
        assert!(auth.login("a@b.c", &password()).await.is_err());
        assert_eq!(posts(&http), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn hung_request_times_out() {
    let http = server(|_, _| Reply::Hang);
    let error = auth(&http).login("a@b.c", &password()).await.unwrap_err();
    assert_eq!(error.message, "Connection timed out.");
}

#[tokio::test(start_paused = true)]
async fn attempts_wait_briefly_for_the_build_number() {
    let http = FakeHttp::new(|r, _| match r.path() {
        "/app" => Reply::After(Duration::from_secs(5), Box::new(ok("buildNumber=654321"))),
        "/api/v9/experiments" => ok("{}"),
        _ => ok(r#"{"token":"t"}"#),
    });
    let auth = EmailAuth::new(Arc::new(http), identity(), Arc::new(Cooldowns::new()));
    let started = tokio::time::Instant::now();
    auth.login("a@b.c", &password()).await.unwrap();
    assert_eq!(started.elapsed().as_millis(), 1500);
}
