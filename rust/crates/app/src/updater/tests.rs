use super::{
    apply::{DONE, Helper, apply_and_relaunch, parse_helper, swap_directory_payload},
    github::{check, download, parse_sums},
    install::{Installation, detect_install_kind},
    sweep::{sweep_beside, sweep_temp},
    verify::*,
    *,
};
use aaacord_net::transport::{
    BoxFuture, Headers, HttpRequest, HttpResponse, HttpTransport, Method, Socket, SocketTransport,
    TransportError, Transports,
};
use aaacord_session::TransportGuard;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime},
};
use tempfile::tempdir;

#[test]
fn installation_probes_are_platform_independent() {
    use InstallKind::*;
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("Houki");
    let win = || Installation {
        os: "windows",
        exe: dir.join("houki.exe"),
        ..Default::default()
    };
    let installed = WindowsInstaller {
        install_dir: dir.clone(),
    };
    assert_eq!(
        detect_install_kind(Installation {
            registry: Some(
                dir.to_string_lossy()
                    .to_uppercase()
                    .replace('/', "\\")
                    .into()
            ),
            ..win()
        }),
        installed
    );
    assert_eq!(
        detect_install_kind(win()),
        WindowsPortable {
            install_dir: dir.clone()
        }
    );
    assert_eq!(
        detect_install_kind(Installation {
            registry: Some(tmp.path().into()),
            ..win()
        }),
        WindowsPortable {
            install_dir: dir.clone()
        }
    );
    let linux = || Installation {
        os: "linux",
        exe: dir.join("houki"),
        resolved_exe: Some(dir.join("houki")),
        appdir: Some(dir.clone()),
        ..Default::default()
    };
    assert_eq!(detect_install_kind(linux()), LinuxManual);
    assert_eq!(
        detect_install_kind(Installation {
            appimage: Some("relative".into()),
            ..linux()
        }),
        LinuxManual
    );
    let image = tmp.path().join("Houki.AppImage");
    fs::write(&image, b"data").unwrap();
    for appdir in [None, Some(tmp.path().join("editor"))] {
        assert_eq!(
            detect_install_kind(Installation {
                appimage: Some(image.clone()),
                appdir,
                ..linux()
            }),
            LinuxManual
        );
    }
    assert_eq!(
        detect_install_kind(Installation {
            appimage: Some(image.clone()),
            ..linux()
        }),
        LinuxAppImage {
            appimage_path: image.clone()
        }
    );
    for nix in [
        Installation {
            nix_package: true,
            ..linux()
        },
        Installation {
            exe: "/nix/store/example/bin/houki".into(),
            ..linux()
        },
        Installation {
            resolved_exe: Some("/nix/store/actual/bin/houki".into()),
            appimage: Some(image),
            ..linux()
        },
    ] {
        let kind = detect_install_kind(nix);
        assert_eq!(kind, LinuxNix);
        assert!(!kind.supports_auto_check() && !kind.can_self_update());
    }
    assert_eq!(detect_install_kind(Installation::default()), Other);
    assert!(LinuxManual.supports_auto_check());
}

#[test]
fn sums_require_exact_unambiguous_sha256() {
    let hash = "ab".repeat(32);
    let text = format!(
        "# files\r\n{}  ./one\r\n{hash}\t*two\n{hash} *./one\n",
        hash.to_uppercase()
    );
    let entries = parse_sums(text.as_bytes()).unwrap();
    assert_eq!(entries["one"], hash);
    assert_eq!(entries["two"], hash);
    for invalid in [
        "short  bad".to_string(),
        format!("{}  bad", "g".repeat(64)),
        format!("{hash}  x\n{} *./x", "0".repeat(64)),
        format!("{hash}  *"),
    ] {
        assert!(parse_sums(invalid.as_bytes()).is_err());
    }
    assert!(verify_checksum(&hash.to_uppercase(), &hash).is_ok());
    assert!(verify_checksum("", "").is_err());
    assert!(verify_checksum(&hash, &"00".repeat(32)).is_err());
}

struct Script(Mutex<VecDeque<HttpResponse>>);
impl HttpTransport for Script {
    fn send(
        &self,
        req: HttpRequest,
        limit: usize,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        assert_eq!(req.method, Method::Get);
        assert!(!req.headers.contains("Authorization"));
        assert_eq!(
            req.headers.get("User-Agent"),
            Some(concat!("houki/", env!("CARGO_PKG_VERSION")))
        );
        assert_eq!(
            req.headers.get("Accept"),
            Some("application/vnd.github+json")
        );
        assert_eq!(req.headers.get("X-GitHub-Api-Version"), Some("2022-11-28"));
        assert!(matches!(limit, 524288 | 65536 | 268435456));
        let next = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        Box::pin(async move { Ok(next) })
    }
}

struct NoSockets;
impl SocketTransport for NoSockets {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Headers,
        _: usize,
    ) -> BoxFuture<'a, std::result::Result<Socket, TransportError>> {
        panic!("unexpected socket")
    }
}

fn fake(replies: impl IntoIterator<Item = HttpResponse>) -> TransportGuard {
    TransportGuard::injected(Transports::new(
        Script(Mutex::new(replies.into_iter().collect())),
        NoSockets,
    ))
}

fn ok(data: impl Into<Vec<u8>>) -> HttpResponse {
    HttpResponse {
        status: 200,
        body: data.into(),
        ..Default::default()
    }
}

fn redirect(location: &str) -> HttpResponse {
    let mut headers = Headers::new();
    headers.add("Location", location);
    HttpResponse {
        status: 302,
        headers,
        ..Default::default()
    }
}

const ZIP: &str = "houki-99.0.0-win-x64.zip";
const EXE: &str = "houki-99.0.0-win-x64-setup.exe";
const IMAGE: &str = "houki-99.0.0-x86_64.AppImage";
fn asset(name: &str) -> Value {
    json!({"name":name, "browser_download_url":format!("{}/download/v99.0.0/{name}", github::RELEASES)})
}

fn release(names: &[&str]) -> Value {
    json!({"tag_name":"v99.0.0", "body":"New\u{202e} build\r\nnotes", "html_url":"https://evil.example.com/",
        "assets":names.iter().map(|name| asset(name)).collect::<Vec<_>>()})
}

fn sha(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn stable_semver_strictly_newer_only() {
    let current = env!("CARGO_PKG_VERSION");
    for tag in [
        current,
        &format!("v{current}+build"),
        "0.0.1",
        "99.0.0-beta.1",
    ] {
        let guard = fake([ok(json!({"tag_name":tag}).to_string())]);
        assert!(run(check(&guard, &InstallKind::Other)).unwrap().is_none());
    }
    for key in ["draft", "prerelease"] {
        let mut info = release(&[]);
        info[key] = json!(true);
        assert!(
            run(check(&fake([ok(info.to_string())]), &InstallKind::Other))
                .unwrap()
                .is_none()
        );
    }
    for tag in ["V99.0.0", "v99.0.0", "99.0.0"] {
        let guard = fake([ok(json!({"tag_name":tag}).to_string())]);
        assert!(
            run(check(&guard, &InstallKind::LinuxManual))
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn platform_assets_and_fail_closed_checksums() {
    let tmp = tempdir().unwrap();
    let install_dir = tmp.path().to_path_buf();
    let setup = InstallKind::WindowsInstaller {
        install_dir: install_dir.clone(),
    };
    let portable = InstallKind::WindowsPortable { install_dir };
    let image = InstallKind::LinuxAppImage {
        appimage_path: tmp.path().join("app"),
    };
    let hash = sha(b"new");
    let sums = format!("{hash}  {ZIP}\n{hash} *{EXE}\n{hash}  {IMAGE}");
    let mut info = release(&[ZIP, IMAGE, EXE, github::CHECKSUMS]);
    info["assets"][0]["digest"] = json!(format!("sha256:{hash}"));
    for (kind, expected) in [(&setup, EXE), (&portable, ZIP), (&image, IMAGE)] {
        let guard = fake([ok(info.to_string()), ok(sums.clone())]);
        let update = run(check(&guard, kind)).unwrap().unwrap();
        assert_eq!(update.download.unwrap().name, expected);
        assert_eq!(update.url, github::RELEASES);
        assert!(!guard.real_attempted());
    }
    let guard = fake([
        ok(release(&[ZIP, github::CHECKSUMS]).to_string()),
        ok(sums.clone()),
    ]);
    assert_eq!(
        run(check(&guard, &setup))
            .unwrap()
            .unwrap()
            .download
            .unwrap()
            .name,
        ZIP
    );
    let guard = fake([ok(release(&[ZIP]).to_string())]);
    let update = run(check(&guard, &portable)).unwrap().unwrap();
    assert!(
        update.download.is_none()
            && update
                .unavailable_reason
                .unwrap()
                .contains(github::CHECKSUMS)
    );
    assert!(run(check(&fake([ok(info.to_string()), ok("")]), &portable)).is_err());
    info["assets"][0]["digest"] = json!(format!("sha256:{}", sha(b"other")));
    assert!(run(check(&fake([ok(info.to_string()), ok(sums)]), &portable)).is_err());
    for kind in [
        InstallKind::LinuxNix,
        InstallKind::LinuxManual,
        InstallKind::Other,
    ] {
        let update = run(check(&fake([ok(info.to_string())]), &kind))
            .unwrap()
            .unwrap();
        assert!(update.download.is_none());
    }
}

fn verified_asset(guard: &TransportGuard, kind: &InstallKind) -> github::Download {
    run(check(guard, kind)).unwrap().unwrap().download.unwrap()
}

fn script(name: &str, expected: &[u8], actual: &[u8]) -> TransportGuard {
    let mut info = release(&[name, github::CHECKSUMS]);
    let hash = sha(expected);
    info["assets"][0]["digest"] = json!(format!("sha256:{hash}"));
    fake([
        ok(info.to_string()),
        ok(format!("{hash} *{name}")),
        redirect("https://objects.githubusercontent.com/file"),
        ok(actual),
    ])
}

#[test]
fn guarded_download_redirects_progress_and_tampering() {
    let tmp = tempdir().unwrap();
    let kind = InstallKind::WindowsPortable {
        install_dir: tmp.path().into(),
    };
    let path = tmp.path().join("download");
    let guard = script(ZIP, b"new", b"new");
    let asset = verified_asset(&guard, &kind);
    let mut progress = None;
    run(download(&guard, &asset, &path, |count, size| {
        progress = Some((count, size))
    }))
    .unwrap();
    assert_eq!(progress, Some((3, Some(3))));
    assert_eq!(sha256_file(&path).unwrap(), sha(b"new"));
    assert!(!guard.real_attempted());
    fs::remove_file(&path).unwrap();
    let tampered = script(ZIP, b"new", b"bad");
    let asset = verified_asset(&tampered, &kind);
    assert!(run(download(&tampered, &asset, &path, |_, _| {})).is_err());
    assert!(!path.exists());

    let offline = TransportGuard::offline();
    assert!(matches!(
        run(check(&offline, &kind)),
        Err(UpdateError::Offline)
    ));
    assert!(matches!(
        run(download(&offline, &asset, &path, |_, _| {})),
        Err(UpdateError::Offline)
    ));
    assert!(matches!(
        run(prepare(&InstallKind::LinuxNix, &offline, &asset, |_, _| {})),
        Err(UpdateError::ManagedByNix)
    ));
    assert!(matches!(
        run(prepare(
            &InstallKind::LinuxManual,
            &offline,
            &asset,
            |_, _| {}
        )),
        Err(UpdateError::SelfUpdateUnsupported)
    ));
    assert_eq!(offline.refused_attempts(), 2);
    assert!(!offline.real_attempted() && !path.exists());

    for url in [
        "http://github.com/file",
        "https://evil.example.com/",
        "https://user@github.com/path",
        "https://github.com:444/file",
    ] {
        assert!(run(download(&fake([redirect(url)]), &asset, &path, |_, _| {})).is_err());
    }
    let looped = fake((0..6).map(|_| redirect("https://github.com/file")));
    assert!(run(download(&looped, &asset, &path, |_, _| {})).is_err());
    assert!(!path.exists());
}

#[test]
fn reject_external_initial_assets_and_oversize_responses() {
    let tmp = tempdir().unwrap();
    let kind = InstallKind::WindowsPortable {
        install_dir: tmp.path().into(),
    };
    for raw in [
        "http://github.com/meowrisa/houki/releases/download/x",
        "https://evil.example.com/meowrisa/houki/releases/download/x",
        "https://github.com/wrong/releases/download/x",
        "https://github.com/meowrisa/houki/releases/download/../other",
    ] {
        let mut info = release(&[ZIP, github::CHECKSUMS]);
        info["assets"][0]["browser_download_url"] = json!(raw);
        assert!(run(check(&fake([ok(info.to_string())]), &kind)).is_err());
    }
    assert!(run(check(&fake([ok(vec![0; 524289])]), &kind)).is_err());
    let large = fake([
        ok(release(&[ZIP, github::CHECKSUMS]).to_string()),
        ok(vec![0; 65537]),
    ]);
    assert!(run(check(&large, &kind)).is_err());
}

fn executable(magic: &[u8]) -> Vec<u8> {
    let mut body = vec![0; 128];
    body[..magic.len()].copy_from_slice(magic);
    body
}

fn archive(path: &Path, extra: Option<&str>, dll: bool, magic: &[u8]) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for name in ["houki.exe", "libdave.dll", "assets/twemoji-17.0.3.zip"]
        .into_iter()
        .chain(extra)
    {
        if name == "libdave.dll" && !dll {
            continue;
        }
        if name == "link" {
            zip.add_symlink("link", "../escape", options).unwrap();
        } else {
            zip.start_file(name, options).unwrap();
            zip.write_all(&executable(magic)).unwrap();
        }
    }
    zip.finish().unwrap();
}

#[test]
fn windows_extraction_and_fallback_reject_unsafe_or_incomplete_archives() {
    let tmp = tempdir().unwrap();
    let zip = tmp.path().join("payload.zip");
    for extra in [
        "../evil",
        "/absolute",
        r"..\evil",
        r"C:\evil",
        r"\evil",
        "link",
        "dir/../evil",
        "file:stream",
    ] {
        let stage = tempdir().unwrap();
        archive(&zip, Some(extra), true, b"MZ");
        assert!(
            extract_windows_zip_verified(&zip, stage.path()).is_err(),
            "{extra}"
        );
    }
    for (dll, magic) in [(false, b"MZ"), (true, b"XX")] {
        let stage = tempdir().unwrap();
        archive(&zip, None, dll, magic);
        assert!(extract_windows_zip_verified(&zip, stage.path()).is_err());
    }
    archive(&zip, None, true, b"MZ");
    let stage = tempdir().unwrap();
    extract_windows_zip_verified(&zip, stage.path()).unwrap();
    let bytes = fs::read(&zip).unwrap();
    let guard = script(ZIP, &bytes, &bytes);
    let kind = InstallKind::WindowsInstaller {
        install_dir: tmp.path().into(),
    };
    let asset = verified_asset(&guard, &kind);
    let prepared = run(prepare(&kind, &guard, &asset, |_, _| {})).unwrap();
    assert_eq!(tmp.path().read_dir().unwrap().count(), 2);
    drop(prepared);
    assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
}

#[test]
fn portable_swap_restores_every_file_on_error() {
    let src = tempdir().unwrap();
    let dst = tempdir().unwrap();
    let target = dst.path();
    fs::write(target.join("user"), "user").unwrap();
    fs::write(target.join("a"), "old").unwrap();
    fs::write(target.join("b"), "old").unwrap();
    for name in ["a", "b", "libdave.dll", "houki.exe"] {
        fs::write(src.path().join(name), "new").unwrap();
    }
    fs::create_dir(target.join("houki.exe")).unwrap();
    assert!(swap_directory_payload(src.path(), target).is_err());
    for name in ["a", "b"] {
        assert_eq!(fs::read(target.join(name)).unwrap(), b"old");
    }
    assert!(!target.join("libdave.dll").exists());
    assert_eq!(target.read_dir().unwrap().count(), 4);
    fs::remove_dir(target.join("houki.exe")).unwrap();
    swap_directory_payload(src.path(), target).unwrap();
    assert_eq!(target.read_dir().unwrap().count(), 5);
    for name in ["a", "b", "libdave.dll", "houki.exe"] {
        assert_eq!(fs::read(target.join(name)).unwrap(), b"new");
    }
    assert_eq!(fs::read(target.join("user")).unwrap(), b"user");
}

#[cfg(unix)]
#[test]
fn appimage_commit_is_atomic_and_only_after_verification() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("Houki.AppImage");
    let config = tmp.path().join("config");
    fs::create_dir(&config).unwrap();
    fs::write(config.join("settings"), "untouched").unwrap();
    fs::write(&path, "old").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let kind = InstallKind::LinuxAppImage {
        appimage_path: path.clone(),
    };
    let new = executable(b"\x7fELF");
    for (expected, actual) in [(&new[..], &b"bad"[..]), (&b"bad"[..], &b"bad"[..])] {
        let guard = script(IMAGE, expected, actual);
        let asset = verified_asset(&guard, &kind);
        assert!(run(prepare(&kind, &guard, &asset, |_, _| {})).is_err());
        assert_eq!(tmp.path().read_dir().unwrap().count(), 2);
    }
    let guard = script(IMAGE, &new, &new);
    let prepared = run(prepare(
        &kind,
        &guard,
        &verified_asset(&guard, &kind),
        |_, _| {},
    ))
    .unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"old");
    prepared.replace_image().unwrap();
    assert_eq!(fs::read(&path).unwrap(), new);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o740);
    assert_eq!(fs::read(config.join("settings")).unwrap(), b"untouched");
    assert_eq!(tmp.path().read_dir().unwrap().count(), 2);
}

#[test]
fn helper_options_require_safe_cleanup_and_complete_arguments() {
    let parse = |line: &str| parse_helper(line.split_whitespace().map(Into::into));
    assert!(matches!(
        parse("--update-failed").unwrap(),
        Some(Helper::Failed(message)) if message.contains("previous version was kept")
    ));
    assert!(matches!(
        parse("--restore-failed").unwrap(),
        Some(Helper::Failed(message)) if message.contains("download Houki again")
    ));
    assert!(parse("--update-failed extra").is_err());
    assert!(parse("--restore-failed --update-failed").is_err());
    assert!(
        matches!(parse("--cleanup-update .houki-update-a --restore-failed").unwrap(), Some(Helper::Cleanup { failure: Some(message), .. }) if message.contains("download Houki again"))
    );
    assert!(parse("--cleanup-update .houki-update-a --restore-failed --update-failed").is_err());
    assert!(matches!(parse("--apply-update --wait-pid 7 --source dir --target install --cleanup-dir .houki-update-123 --relaunch").unwrap(),
        Some(Helper::Apply { pid:7, relaunch:true, .. })));
    assert!(matches!(
        parse("--cleanup-update .houki-update-a --wait-pid 42").unwrap(),
        Some(Helper::Cleanup {
            pid: Some(42),
            failure: None,
            ..
        })
    ));
    assert!(matches!(
        parse("--cleanup-update .houki-update-a --wait-pid 42 --update-failed").unwrap(),
        Some(Helper::Cleanup {
            failure: Some(_),
            ..
        })
    ));
    assert!(matches!(
        parse("--after-update 42").unwrap(),
        Some(Helper::After { pid: 42 })
    ));
    assert!(matches!(
        parse("--cleanup-update .houki-update-a").unwrap(),
        Some(Helper::Cleanup { pid: None, .. })
    ));
    for bad in [
        "--cleanup-update workspace",
        "--cleanup-update .houki-update-a/..",
        "--cleanup-update .houki-update-a --wait-pid 0",
        "--apply-update --source x",
        "--cleanup-update",
        "--after-update",
        "--after-update 0",
        "--after-update 7 --demo",
    ] {
        assert!(parse(bad).is_err());
    }
    assert!(parse("--demo").unwrap().is_none());
}

fn payload(dir: &Path, body: &[u8]) {
    fs::create_dir_all(dir.join("assets")).unwrap();
    for name in ["houki.exe", "libdave.dll", "assets/twemoji-17.0.3.zip"] {
        let mut data = executable(b"MZ");
        data.extend_from_slice(body);
        fs::write(dir.join(name), data).unwrap();
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_helper_relaunches_after_success_and_after_a_restored_failure() {
    let src = tempdir().unwrap();
    let dst = tempdir().unwrap();
    payload(src.path(), b"new");
    payload(dst.path(), b"old");
    let exe = || fs::read(dst.path().join("houki.exe")).unwrap();
    let apply_after = |waited, relaunch| {
        let mut launched = None;
        let result = apply_and_relaunch(
            waited,
            src.path(),
            dst.path(),
            Path::new(".houki-update-x"),
            relaunch,
            |command| {
                launched = Some(command.get_args().any(|arg| arg == "--update-failed"));
                Ok(())
            },
        );
        (result.is_ok(), launched)
    };
    let apply = |relaunch| apply_after(Ok(()), relaunch);
    let stuck = UpdateError::Invalid("still running");
    assert_eq!(apply_after(Err(stuck), true), (false, Some(true)));
    assert!(exe().ends_with(b"old"));
    // A folder where a file belongs makes the swap fail part way.
    fs::write(src.path().join("z"), "new").unwrap();
    fs::create_dir(dst.path().join("z")).unwrap();
    assert_eq!(apply(true), (false, Some(true)));
    assert!(exe().ends_with(b"old"));
    assert_eq!(apply(false), (false, None));
    fs::remove_dir(dst.path().join("z")).unwrap();
    assert_eq!(apply(true), (true, Some(false)));
    assert!(exe().ends_with(b"new"));
    assert!(
        !names(dst.path())
            .iter()
            .any(|name| name.starts_with(".houki-"))
    );
}

#[test]
fn sweeping_removes_only_old_leftovers_of_ours() {
    let tmp = tempdir().unwrap();
    let temp = tempdir().unwrap();
    let dir = tmp.path();
    payload(dir, b"app");
    let id = "0b7e1c9a-4d2f-4a51-9a3e-2f6c8d1b5e70";
    let staging = format!(".houki-update-{id}");
    fs::create_dir(dir.join(&staging)).unwrap();
    fs::write(dir.join(&staging).join("archive.zip"), "x").unwrap();
    let part = format!(".houki-update-{id}.AppImage.part");
    let probe = format!(".houki-update-{id}.probe");
    let done = format!(".houki-backup-{id}");
    let needed = ".houki-backup-5f0d9a52-7c1e-4b8a-a6d3-91e4c2b7f018";
    for name in [&part, &probe] {
        fs::write(dir.join(name), "x").unwrap();
    }
    for (name, marked) in [(done.as_str(), true), (needed, false)] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("0"), "original").unwrap();
        if marked {
            fs::write(dir.join(name).join(DONE), "").unwrap();
        }
    }
    // Lookalikes, including ours with the wrong type.
    let others = [
        ".houki-update-notes",
        "houki-update-0b7e1c9a",
        ".houki-update-0b7e1c9a-4d2f-4a51-9a3e-2f6c8d1b5e70.bak",
        ".houki-update-11111111-2222-3333-4444-555555555555.AppImage.part",
    ];
    for name in &others[..3] {
        fs::write(dir.join(name), "mine").unwrap();
    }
    fs::create_dir(dir.join(others[3])).unwrap();
    let setup = format!("houki-update-{id}");
    fs::create_dir(temp.path().join(&setup)).unwrap();
    fs::write(temp.path().join(&setup).join("setup.exe"), "x").unwrap();
    fs::create_dir(temp.path().join(&staging)).unwrap();

    let now = SystemTime::now();
    let later = now + Duration::from_secs(2 * 24 * 60 * 60);
    let before = names(dir);
    sweep_beside(dir, now);
    sweep_temp(temp.path(), now);
    assert_eq!(names(dir), before);
    assert!(temp.path().join(&setup).exists());

    // Nothing is taken from the backups of an incomplete install.
    fs::rename(dir.join("libdave.dll"), dir.join("moved")).unwrap();
    sweep_beside(dir, later);
    assert!(dir.join(&done).join("0").exists() && dir.join(needed).exists());
    assert!(
        !dir.join(&staging).exists() && !dir.join(&part).exists() && !dir.join(&probe).exists()
    );
    fs::rename(dir.join("moved"), dir.join("libdave.dll")).unwrap();

    sweep_beside(dir, later);
    assert!(!dir.join(&done).exists());
    assert_eq!(fs::read(dir.join(needed).join("0")).unwrap(), b"original");
    for name in others {
        assert!(dir.join(name).exists(), "{name}");
    }
    sweep_temp(temp.path(), later);
    assert_eq!(names(temp.path()), [staging]);
}

#[cfg(unix)]
#[test]
fn sweeping_never_follows_links() {
    let tmp = tempdir().unwrap();
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("keep"), "x").unwrap();
    let name = ".houki-update-0b7e1c9a-4d2f-4a51-9a3e-2f6c8d1b5e70";
    std::os::unix::fs::symlink(outside.path(), tmp.path().join(name)).unwrap();
    sweep_beside(
        tmp.path(),
        SystemTime::now() + Duration::from_secs(2 * 24 * 60 * 60),
    );
    assert!(tmp.path().join(name).is_symlink() && outside.path().join("keep").exists());
}

#[test]
fn appimage_relaunch_preserves_extraction_mode() {
    for (dir, extracted) in [("appimage_extracted_123", true), (".mount_houki", false)] {
        let command = apply::appimage_command(Path::new("Houki.AppImage"), Some(Path::new(dir)));
        assert_eq!(
            command.get_envs().any(
                |(key, value)| key == "APPIMAGE_EXTRACT_AND_RUN" && value == Some("1".as_ref())
            ),
            extracted
        );
    }
}
