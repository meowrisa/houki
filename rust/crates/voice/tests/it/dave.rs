use crate::support::{CHANNEL, MediaServer, Pair, dave, random, split};
use aaacord_voice::dave::protocol::{DaveProtocol, Send};
use aaacord_voice::dave::{DLL_SHA256, Dave, DaveError, DaveGroup, MediaKind, Outcome};
use serde_json::json;

fn encrypt(group: &mut DaveGroup, frame: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    group
        .encrypt(MediaKind::Audio, frame, &mut out)
        .unwrap()
        .then_some(out)
}

fn decrypt(group: &mut DaveGroup, from: &str, data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    group
        .decrypt(from, MediaKind::Audio, data, &mut out)
        .then_some(out)
}

#[test]
fn missing_or_altered_module_fails_closed() {
    let absent = std::env::temp_dir().join("aaacord-voice-no-such-libdave.dll");
    assert_eq!(Dave::load(&absent).unwrap_err(), DaveError::Missing);
    assert_eq!(
        Dave::load_verified(&absent, DLL_SHA256).unwrap_err(),
        DaveError::Missing
    );
    // A relative name must never be searched for on the path.
    assert!(Dave::load(std::path::Path::new("libdave.dll")).is_err());
    let wrong = std::env::temp_dir().join(format!("aaacord-voice-{}.dll", std::process::id()));
    std::fs::write(&wrong, b"not the module").unwrap();
    assert_eq!(
        Dave::load_verified(&wrong, DLL_SHA256).unwrap_err(),
        DaveError::Checksum
    );
    std::fs::remove_file(wrong).unwrap();
    assert!(dave().max_protocol_version() >= 1);
}

#[test]
fn two_members_exchange_protected_audio() {
    let server = MediaServer::new();
    let mut a = DaveGroup::new(&dave(), CHANNEL, "101", 701).unwrap();
    let mut b = DaveGroup::new(&dave(), CHANNEL, "102", 702).unwrap();
    a.external_sender(&server.external());
    a.begin().unwrap();
    let package = b.begin().unwrap();
    b.external_sender(&server.external());
    assert!(encrypt(&mut a, &[1, 2, 3]).is_none() && !b.ready());
    a.member("102", true).unwrap();
    b.member("101", true).unwrap();
    let messages = a.propose(&server.add(CHANNEL, &package)).unwrap();
    let (commit, welcome) = split(&messages);
    assert_eq!(a.commit(5, false, commit).unwrap(), Outcome::Prepared);
    assert_eq!(b.commit(5, true, welcome).unwrap(), Outcome::Prepared);
    assert!(encrypt(&mut a, &[1, 2, 3]).is_none(), "held until execute");
    a.execute(5).unwrap();
    b.execute(5).unwrap();
    assert!(a.ready() && b.ready());
    assert_eq!(a.privacy_code().map(str::len), Some(35));
    assert_eq!(a.privacy_code(), b.privacy_code());

    let audio = random::<150>();
    let cipher = encrypt(&mut a, &audio).unwrap();
    assert_ne!(cipher, audio);
    assert_eq!(decrypt(&mut b, "101", &cipher).unwrap(), audio);
    assert!(decrypt(&mut b, "101", &cipher).is_none(), "duplicate");
    assert!(decrypt(&mut b, "999", &cipher).is_none(), "unknown sender");
    let back = encrypt(&mut b, &audio).unwrap();
    assert_eq!(decrypt(&mut a, "102", &back).unwrap(), audio);
    let mut tampered = encrypt(&mut a, &audio).unwrap();
    tampered[3] ^= 1;
    assert!(decrypt(&mut b, "101", &tampered).is_none());

    a.member("102", false).unwrap();
    assert!(!a.ready() && a.privacy_code().is_none());
    assert!(encrypt(&mut a, &audio).is_none(), "peer left, media closed");
    assert_ne!(b.begin().unwrap(), package);
    assert!(!b.ready(), "fresh MLS session after reset");
}

#[test]
fn transitions_execute_once_and_survive_reset() {
    let mut pair = Pair::new();
    assert_eq!(pair.commit(5), (Outcome::Prepared, Outcome::Prepared));
    pair.host.execute(5).unwrap();
    pair.peer.execute(5).unwrap();
    assert!(pair.host.ready() && pair.peer.ready());
    pair.host.execute(0).unwrap();
    assert!(pair.host.ready(), "transition zero keeps the group ready");
    pair.host.prepare(5);
    pair.host.execute(5).unwrap();
    assert_eq!(pair.host.execute(5).unwrap_err(), DaveError::Transition);

    // A staged transition still applies when the peer leaves first.
    let mut solo = Pair::new();
    assert_eq!(solo.commit(4), (Outcome::Prepared, Outcome::Prepared));
    solo.host.member("102", false).unwrap();
    solo.host.execute(4).unwrap();
    assert!(solo.host.ready());
    assert_eq!(solo.host.privacy_code().map(str::len), Some(35));
    assert!(encrypt(&mut solo.host, &[1, 2, 3]).is_some());
    solo.host.member("102", false).unwrap();
    assert!(!solo.host.begin().unwrap().is_empty());
    assert!(!solo.host.ready() && !solo.host.established());
    assert!(encrypt(&mut solo.host, &[1, 2, 3]).is_none());

    assert_eq!(solo.commit(8), (Outcome::Prepared, Outcome::Prepared));
    solo.host.prepare(8);
    solo.host.execute(8).unwrap();
    solo.peer.execute(8).unwrap();
    assert_eq!(solo.host.privacy_code(), solo.peer.privacy_code());
    let audio = random::<40>();
    let cipher = encrypt(&mut solo.host, &audio).unwrap();
    assert_eq!(decrypt(&mut solo.peer, "101", &cipher).unwrap(), audio);

    let mut zero = Pair::new();
    assert_eq!(zero.commit(0), (Outcome::Applied, Outcome::Applied));
    assert!(zero.host.ready() && zero.peer.ready());
    assert_eq!(zero.host.privacy_code(), zero.peer.privacy_code());
}

#[test]
fn video_shares_the_encryptor_on_its_own_source() {
    let mut pair = Pair::ready();
    let mut out = Vec::new();
    assert_eq!(
        pair.host.encrypt(MediaKind::Video, &[0; 32], &mut out),
        Err(DaveError::VideoSource)
    );
    assert_eq!(pair.host.assign_video(701), Err(DaveError::VideoSource));
    pair.host.assign_video(703).unwrap();
    // A minimal Annex B IDR slice.
    let mut frame = vec![0, 0, 0, 1, 0x65, 0x88, 0x84];
    frame.extend_from_slice(&[0x5a; 200]);
    assert!(
        pair.host
            .encrypt(MediaKind::Video, &frame, &mut out)
            .unwrap()
    );
    let mut clear = Vec::new();
    assert!(pair.peer.decrypt("101", MediaKind::Video, &out, &mut clear));
    assert_eq!(clear, frame);
}

#[test]
fn identities_and_limits() {
    assert!(matches!(
        DaveGroup::new(&dave(), CHANNEL, "name", 1),
        Err(DaveError::Identity)
    ));
    assert!(matches!(
        DaveGroup::new(&dave(), 0, "101", 1),
        Err(DaveError::Identity)
    ));
    let mut group = DaveGroup::new(&dave(), CHANNEL, "101", 1).unwrap();
    group.member("101", true).unwrap();
    group.member("not-a-user", true).unwrap();
    for id in 1000..1512u32 {
        group.member(&id.to_string(), true).unwrap();
    }
    assert_eq!(group.member("5000", true), Err(DaveError::Participants));
}

#[test]
fn protocol_refuses_downgrades_and_bad_epochs() {
    let mut protocol = DaveProtocol::new(dave());
    let mut out = Vec::new();
    assert_eq!(
        protocol.binary(27, &[0], &mut out),
        Err(DaveError::Early),
        "proposals before the group"
    );
    protocol.join("102").unwrap();
    protocol
        .binary(25, &MediaServer::new().external(), &mut out)
        .unwrap();
    protocol.create(CHANNEL, "101", 701).unwrap();
    assert_eq!(protocol.participants(), 1);
    assert!(matches!(protocol.begin(), Ok(Send::Binary { op: 26, .. })));

    let downgrade = json!({ "protocol_version": 0, "transition_id": 0 });
    assert_eq!(
        protocol.json(21, &downgrade, &mut out),
        Err(DaveError::Downgrade)
    );
    let epoch = |epoch: u8, version: u8| json!({ "protocol_version": version, "epoch": epoch });
    assert_eq!(
        protocol.json(24, &epoch(0, 1), &mut out),
        Err(DaveError::InvalidEpoch)
    );
    assert_eq!(
        protocol.json(24, &epoch(1, 2), &mut out),
        Err(DaveError::Version)
    );
    assert_eq!(protocol.json(24, &epoch(2, 1), &mut out), Ok(false));
    assert!(out.is_empty());
    assert_eq!(protocol.json(24, &epoch(1, 1), &mut out), Ok(true));
    assert!(matches!(out.pop(), Some(Send::Binary { op: 26, .. })));
    assert_eq!(
        protocol.json(22, &json!({}), &mut out),
        Err(DaveError::MissingTransition)
    );
    assert_eq!(
        protocol.json(22, &json!({ "transition_id": 77 }), &mut out),
        Err(DaveError::Transition)
    );
}

#[test]
fn unverifiable_welcomes_reset_twice_then_give_up() {
    let mut protocol = DaveProtocol::new(dave());
    let mut out = Vec::new();
    protocol
        .binary(25, &MediaServer::new().external(), &mut out)
        .unwrap();
    protocol.create(CHANNEL, "101", 701).unwrap();
    protocol.begin().unwrap();
    assert_eq!(
        protocol.binary(30, &[0, 3], &mut out),
        Err(DaveError::MissingTransition)
    );
    let welcome = [0, 3, 1, 2, 3, 4];
    for _ in 0..2 {
        out.clear();
        assert_eq!(protocol.binary(30, &welcome, &mut out), Ok(true));
        assert_eq!(
            out[0],
            Send::Json {
                op: 31,
                d: json!({ "transition_id": 3 })
            }
        );
        assert!(matches!(out[1], Send::Binary { op: 26, .. }));
    }
    assert_eq!(
        protocol.binary(30, &welcome, &mut out),
        Err(DaveError::Unverified)
    );
}

/// A member who has only published its key package ignores another epoch's commit.
#[test]
fn an_ignored_commit_may_still_execute() {
    let mut pair = Pair::new();
    let package = pair.peer.begin().unwrap();
    pair.host.member("102", true).unwrap();
    let messages = pair
        .host
        .propose(&pair.server.add(CHANNEL, &package))
        .unwrap();
    let (commit, _) = split(&messages);

    let mut protocol = DaveProtocol::new(dave());
    protocol
        .binary(25, &pair.server.external(), &mut Vec::new())
        .unwrap();
    protocol.create(CHANNEL, "103", 703).unwrap();
    protocol.begin().unwrap();
    let mut body = vec![0, 4];
    body.extend_from_slice(commit);
    let mut out = Vec::new();
    protocol.binary(29, &body, &mut out).unwrap();
    assert!(out.is_empty(), "ignored, not refused: {out:?}");
    let execute = json!({ "transition_id": 4 });
    assert!(protocol.json(22, &execute, &mut out).is_ok());
    assert!(!protocol.ready(), "nothing to send or receive with");
}

/// The gateway can announce a participant before the commit that adds them.
#[test]
fn a_participant_not_yet_in_the_epoch_does_not_invalidate_a_commit() {
    let mut pair = Pair::new();
    pair.host.member("103", true).unwrap();
    assert_eq!(pair.commit(0), (Outcome::Applied, Outcome::Applied));
    let mut out = Vec::new();
    assert!(
        !pair
            .host
            .decrypt("103", MediaKind::Audio, &[1; 32], &mut out)
    );
}
