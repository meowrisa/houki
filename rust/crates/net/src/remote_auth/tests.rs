use super::*;
use crate::test_support::{FakeHttp, FakeSockets, Peer, Reply, identity, ok, status, transports};
use rsa::RsaPublicKey;
use rsa::pkcs8::DecodePublicKey as _;
use std::sync::Mutex;
use tokio::task::JoinHandle;

type Updates = Arc<Mutex<Vec<RemoteAuthUpdate>>>;

struct Phone {
    key: Arc<Mutex<Option<RsaPublicKey>>>,
}

fn encrypt(key: &RsaPublicKey, data: &[u8]) -> String {
    STANDARD.encode(
        key.encrypt(&mut rand::rngs::OsRng, Oaep::new::<Sha256>(), data)
            .unwrap(),
    )
}

impl Phone {
    fn new() -> Self {
        Self {
            key: Arc::default(),
        }
    }

    /// Init, nonce proof, then the QR fingerprint.
    async fn handshake(&self, peer: &mut Peer, fingerprint: Option<&str>) -> RsaPublicKey {
        peer.feed(json!({"op": "hello", "heartbeat_interval": 150_000, "timeout_ms": 120_000}));
        let init = peer.next().await;
        assert_eq!(init["op"], "init");
        let der = STANDARD
            .decode(init["encoded_public_key"].as_str().unwrap())
            .unwrap();
        let key = RsaPublicKey::from_public_key_der(&der).unwrap();
        *self.key.lock().unwrap() = Some(key.clone());
        let nonce = [9u8, 8, 7, 6, 5, 4, 3, 2];
        peer.feed(json!({"op": "nonce_proof", "encrypted_nonce": encrypt(&key, &nonce)}));
        assert_eq!(
            peer.next().await,
            json!({"op": "nonce_proof", "nonce": URL_SAFE_NO_PAD.encode(nonce)})
        );
        let own = URL_SAFE_NO_PAD.encode(Sha256::digest(&der));
        peer.feed(json!({"op": "pending_remote_init", "fingerprint": fingerprint.unwrap_or(&own)}));
        key
    }

    /// A server that returns `token` encrypted to whichever key the client last offered.
    fn http(&self, token: &'static str) -> FakeHttp {
        let key = self.key.clone();
        FakeHttp::new(move |r, _| {
            if r.path() == "/api/v9/experiments" {
                return ok(r#"{"fingerprint":"fp-remote"}"#);
            }
            let key = key.lock().unwrap().clone().unwrap();
            ok(&json!({"encrypted_token": encrypt(&key, token.as_bytes())}).to_string())
        })
    }
}

struct Run {
    updates: Updates,
    cancel: CancellationToken,
    task: JoinHandle<Result<Secret, RemoteAuthError>>,
}

fn start(http: &FakeHttp, sockets: &FakeSockets, cooldowns: &Arc<Cooldowns>) -> Run {
    let auth = RemoteAuth::new(transports(http, sockets), identity(), cooldowns.clone());
    let updates = Updates::default();
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let (updates, cancel) = (updates.clone(), cancel.clone());
        async move {
            auth.run(&move |u| updates.lock().unwrap().push(u), &cancel)
                .await
        }
    });
    Run {
        updates,
        cancel,
        task,
    }
}

impl Run {
    async fn result(self) -> Result<Secret, RemoteAuthError> {
        self.task.await.unwrap()
    }

    async fn error(self) -> RemoteAuthError {
        self.result().await.unwrap_err()
    }
}

#[tokio::test(start_paused = true)]
async fn scan_approve_and_receive_the_token() {
    let phone = Phone::new();
    let http = phone.http("mock-session-token");
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    let auth_identity = identity();
    let auth = RemoteAuth::new(
        transports(&http, &sockets),
        auth_identity.clone(),
        Arc::new(Cooldowns::new()),
    );
    assert_eq!((http.calls(), sockets.connects().len()), (0, 0));
    let updates = Updates::default();
    let task = tokio::spawn({
        let updates = updates.clone();
        async move {
            auth.run(
                &move |u| updates.lock().unwrap().push(u),
                &CancellationToken::new(),
            )
            .await
        }
    });
    let key = phone.handshake(&mut peer, None).await;
    peer.feed(json!({"op": "pending_ticket", "encrypted_user_payload": encrypt(&key, b"123456789012345678:0:avatarhash:Mi:ka")}));
    peer.feed(json!({"op": "pending_login", "ticket": "mock-ticket"}));
    let token = task.await.unwrap().unwrap();
    assert_eq!(token.expose(), "mock-session-token");
    assert!(!format!("{token:?}").contains("mock"));

    let connect = sockets.connects()[0].clone();
    assert_eq!(
        (connect.0.as_str(), connect.1),
        (GATEWAY_URL, auth_identity.socket_headers())
    );
    let updates = updates.lock().unwrap().clone();
    assert_eq!(updates[0], RemoteAuthUpdate::Connecting);
    let RemoteAuthUpdate::WaitingForScan { fingerprint, url } = &updates[1] else {
        panic!("no QR")
    };
    assert_eq!(
        (fingerprint.len(), url.clone()),
        (43, format!("https://discord.com/ra/{fingerprint}"))
    );
    assert!(!format!("{updates:?}").contains(fingerprint.as_str()));
    assert!(
        updates[2]
            == RemoteAuthUpdate::Scanned {
                user_id: "123456789012345678".into(),
                username: "Mi:ka".into(),
                avatar: "avatarhash".into()
            }
    );
    assert_eq!(updates[3], RemoteAuthUpdate::Approved);

    let sent = http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (sent[0].method, sent[0].url.as_str()),
        (Method::Get, crate::identity::EXPERIMENTS_URL)
    );
    assert!(sent[0].header("X-Fingerprint").is_none() && sent[0].header("Authorization").is_none());
    assert_eq!(
        (sent[1].method, sent[1].url.as_str()),
        (Method::Post, TICKET_URL)
    );
    assert_eq!(
        sent[1].headers,
        auth_identity.auth_headers(Some("fp-remote"))
    );
    assert_eq!(sent[1].json(), json!({"ticket": "mock-ticket"}));
    assert_eq!(
        auth_identity.fingerprint(),
        "",
        "the exchange fingerprint is not stored"
    );
}

#[tokio::test(start_paused = true)]
async fn foreign_qr_fingerprint_is_refused() {
    let phone = Phone::new();
    let http = phone.http("t");
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    let run = start(&http, &sockets, &Arc::new(Cooldowns::new()));
    phone.handshake(&mut peer, Some("wrong-fingerprint")).await;
    let error = run.error().await;
    assert!(error.stage == RemoteAuthStage::Failed && error.message.contains("unexpected QR"));
    assert_eq!(http.calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn out_of_order_and_bad_packets_fail() {
    for packet in [
        json!({"op": "pending_login", "ticket": "t"}),
        json!({"op": "pending_ticket", "encrypted_user_payload": "AAAA"}),
        json!({"op": "nonce_proof", "encrypted_nonce": "!!"}),
    ] {
        let sockets = FakeSockets::default();
        let peer = sockets.push();
        peer.feed(json!({"op": "hello", "heartbeat_interval": 150_000, "timeout_ms": 120_000}));
        peer.feed(packet);
        let http = FakeHttp::always("{}");
        let error = start(&http, &sockets, &Arc::new(Cooldowns::new()))
            .error()
            .await;
        assert_eq!((error.stage, http.calls()), (RemoteAuthStage::Failed, 0));
    }
    let sockets = FakeSockets::default();
    sockets
        .push()
        .feed(json!({"op": "hello", "heartbeat_interval": 10, "timeout_ms": 120_000}));
    let error = start(
        &FakeHttp::always("{}"),
        &sockets,
        &Arc::new(Cooldowns::new()),
    )
    .error()
    .await;
    assert_eq!(error.message, "QR sign-in could not start.");
}

#[tokio::test(start_paused = true)]
async fn close_codes() {
    for (code, stage) in [
        (4000, RemoteAuthStage::Failed),
        (4002, RemoteAuthStage::Failed),
        (1000, RemoteAuthStage::Canceled),
        (1006, RemoteAuthStage::Failed),
    ] {
        let sockets = FakeSockets::default();
        sockets.push().close(code);
        let error = start(
            &FakeHttp::always("{}"),
            &sockets,
            &Arc::new(Cooldowns::new()),
        )
        .error()
        .await;
        assert_eq!(error.stage, stage, "{code}");
        assert_eq!(sockets.connects().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_from_the_window_or_the_phone() {
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    let phone = Phone::new();
    let run = start(&phone.http("t"), &sockets, &Arc::new(Cooldowns::new()));
    phone.handshake(&mut peer, None).await;
    run.cancel.cancel();
    assert_eq!(run.error().await.stage, RemoteAuthStage::Canceled);

    let mut peer = sockets.push();
    let run = start(&phone.http("t"), &sockets, &Arc::new(Cooldowns::new()));
    phone.handshake(&mut peer, None).await;
    peer.feed(json!({"op": "cancel"}));
    let error = run.error().await;
    assert_eq!(
        (error.stage, error.message.as_str()),
        (RemoteAuthStage::Canceled, "Sign-in canceled on the phone.")
    );
}

#[tokio::test(start_paused = true)]
async fn heartbeats_need_an_ack() {
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    peer.feed(json!({"op": "hello", "heartbeat_interval": 10_000, "timeout_ms": 120_000}));
    let run = start(
        &FakeHttp::always("{}"),
        &sockets,
        &Arc::new(Cooldowns::new()),
    );
    peer.next().await;
    assert_eq!(peer.next().await, json!({"op": "heartbeat"}));
    peer.feed(json!({"op": "heartbeat_ack"}));
    assert_eq!(peer.next().await, json!({"op": "heartbeat"}));
    assert_eq!(run.error().await.message, "Connection stopped.");
}

#[tokio::test(start_paused = true)]
async fn expired_codes_renew_after_a_delay_and_stop_at_four() {
    let sockets = FakeSockets::default();
    for _ in 0..6 {
        sockets.push().close(4003);
    }
    let started = Instant::now();
    let run = start(
        &FakeHttp::always("{}"),
        &sockets,
        &Arc::new(Cooldowns::new()),
    );
    let updates = run.updates.clone();
    let error = run.error().await;
    assert_eq!(error.stage, RemoteAuthStage::Expired);
    assert_eq!(sockets.connects().len(), 5);
    assert_eq!(
        updates
            .lock()
            .unwrap()
            .iter()
            .filter(|u| **u == RemoteAuthUpdate::Expired)
            .count(),
        4
    );
    assert!(started.elapsed() >= Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn session_lifetime_expires_the_code_and_renewal_succeeds() {
    let phone = Phone::new();
    let sockets = FakeSockets::default();
    let mut first = sockets.push();
    let mut second = sockets.push();
    let run = start(
        &phone.http("renewed-token"),
        &sockets,
        &Arc::new(Cooldowns::new()),
    );
    let started = Instant::now();
    phone.handshake(&mut first, None).await;
    let key = phone.handshake(&mut second, None).await;
    assert!(started.elapsed() >= Duration::from_secs(122));
    second.feed(
        json!({"op": "pending_ticket", "encrypted_user_payload": encrypt(&key, b"1:0::Mika")}),
    );
    second.feed(json!({"op": "pending_login", "ticket": "t"}));
    assert_eq!(run.result().await.unwrap().expose(), "renewed-token");
}

/// Exchange answers that must stop the flow without a new code.
#[tokio::test(start_paused = true)]
async fn exchange_rate_limit_and_challenge_stop_and_cool_down() {
    let cases = [
        (429, r#"{"retry_after":7}"#, true, false, 7),
        (400, r#"{"captcha_key":["required"]}"#, false, true, 60),
        (200, r#"{"captcha_key":["required"]}"#, false, true, 60),
    ];
    for (code, body, rate_limited, challenge, wait) in cases {
        let phone = Phone::new();
        let http = FakeHttp::new(move |r, _| {
            if r.path() == "/api/v9/experiments" {
                ok("{}")
            } else {
                status(code, body)
            }
        });
        let sockets = FakeSockets::default();
        let mut peer = sockets.push();
        let cooldowns = Arc::new(Cooldowns::new());
        let run = start(&http, &sockets, &cooldowns);
        phone.handshake(&mut peer, None).await;
        peer.feed(json!({"op": "pending_login", "ticket": "mock-ticket"}));
        let error = run.error().await;
        assert_eq!(
            (error.stage, error.rate_limited, error.challenge),
            (RemoteAuthStage::Failed, rate_limited, challenge)
        );
        assert_eq!(
            error.retry_after,
            rate_limited.then_some(Duration::from_secs(7))
        );
        assert_eq!(sockets.connects().len(), 1);

        let blocked = start(&http, &sockets, &cooldowns).error().await;
        assert_eq!(
            (blocked.rate_limited, blocked.challenge),
            (rate_limited, challenge)
        );
        assert_eq!(sockets.connects().len(), 1, "cooldown blocks a new QR");

        tokio::time::advance(Duration::from_secs(wait + 1)).await;
        assert!(cooldowns.get(COOLDOWN_KEY).is_none());
        let mut peer = sockets.push();
        let run = start(&http, &sockets, &cooldowns);
        phone.handshake(&mut peer, None).await;
        peer.feed(json!({"op": "cancel"}));
        assert_eq!(run.error().await.stage, RemoteAuthStage::Canceled);
    }
}

#[tokio::test(start_paused = true)]
async fn refused_or_unusable_exchange() {
    for reply in [
        status(400, "{}"),
        ok("{}"),
        ok(r#"{"encrypted_token":"%%"}"#),
        Reply::Hang,
    ] {
        let phone = Phone::new();
        let reply = Mutex::new(Some(reply));
        let http = FakeHttp::new(move |r, _| {
            if r.path() == "/api/v9/experiments" {
                status(503, "")
            } else {
                reply.lock().unwrap().take().unwrap()
            }
        });
        let sockets = FakeSockets::default();
        let mut peer = sockets.push();
        let run = start(&http, &sockets, &Arc::new(Cooldowns::new()));
        phone.handshake(&mut peer, None).await;
        peer.feed(json!({"op": "pending_login", "ticket": "t"}));
        let error = run.error().await;
        assert_eq!(error.stage, RemoteAuthStage::Failed);
        assert!(!error.challenge && !error.rate_limited);
    }
    // A decrypted token with spaces is not accepted.
    let phone = Phone::new();
    let http = phone.http("not a token");
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    let run = start(&http, &sockets, &Arc::new(Cooldowns::new()));
    phone.handshake(&mut peer, None).await;
    peer.feed(json!({"op": "pending_login", "ticket": "t"}));
    assert_eq!(
        run.error().await.message,
        "Discord did not approve the sign-in."
    );
}

#[test]
fn qr_matrix() {
    let matrix =
        crate::qr::encode("https://discord.com/ra/abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG")
            .unwrap();
    assert_eq!(matrix.size(), 37);
    assert!(
        matrix.get(0, 0)
            && matrix.get(6, 0)
            && matrix.get(0, 6)
            && !matrix.get(1, 1)
            && matrix.get(3, 3)
    );
    assert!(!matrix.get(37, 0));
    assert!(crate::qr::encode(&"x".repeat(5000)).is_none());
    assert_eq!(
        RemoteAuth::new(
            transports(&FakeHttp::always(""), &FakeSockets::default()),
            identity(),
            Arc::default()
        )
        .renewal_delay(),
        Duration::from_millis(500)
    );
}
