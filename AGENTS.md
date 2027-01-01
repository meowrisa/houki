# AGENTS.md

Instructions for coding agents working in the Houki repository.

## Workspace Layout

The Rust workspace lives in `rust/` (`edition = "2024"`, `resolver = "3"`). Crate dependencies point upward only; internal crate names still use the `aaacord-*` prefix while the shipped binary is `houki`.

| Crate | Path | Purpose |
| --- | --- | --- |
| `aaacord-types` | `rust/crates/types` | Shared plain data types, JSON accessors, and snowflakes. No I/O, async, or UI. |
| `aaacord-state` | `rust/crates/state` | Offline app state: settings, layout, workspace, tabs, groups, palettes, shortcuts. |
| `aaacord-content` | `rust/crates/content` | Message parsing/merging, embeds, components, Markdown, emoji, times, GIF links, search filters. |
| `aaacord-directory` | `rust/crates/directory` | Guild directory, permissions, `READY`, rosters, threads, relationships, and DMs. |
| `aaacord-net` | `rust/crates/net` | Client identity, REST, rate limits, gateway, sign-in flows, and account store. |
| `aaacord-voice` | `rust/crates/voice` | Voice gateway, UDP/RTP, DAVE (`libdave.dll`), Opus, audio engine, cues, memos, and Go Live transport. |
| `aaacord-presence` | `rust/crates/presence` | What runs on this computer: the local connection games use, game detection, and Spotify. Never talks to Discord. |
| `aaacord-pulse` | `rust/crates/pulse` | Linux only: a small PulseAudio protocol client for `voice` and `video`. |
| `aaacord-video` | `rust/crates/video` | Screen capture, H.264 codecs, system sound, and media player: Windows.Graphics.Capture and Media Foundation, or X11, the portal and GStreamer (`fake` feature provides `FakeCapture`). |
| `aaacord-session` | `rust/crates/session` | Live session controller, gateway-to-workspace reducer, paced send pipeline, and call orchestration (injected transports, no UI). |
| `aaacord` (`houki` bin) | `rust/crates/app` | GPUI desktop application, custom widgets (`src/ui/`), shell, demo workspace, benchmark, and shot harness. |

`rust/vendor/gpui_platform_windows` is a patched vendored copy of `gpui_platform_windows = 0.3.0` (referenced via `[patch.crates-io]` in `rust/Cargo.toml`) to support parked-idle Windows frames, and a pop-up opened without focus (the in-app popup) that is never activated, not even by a click, and is created at its final place. Keep both when re-vendoring.

Platform code sits behind `cfg(windows)` and `cfg(target_os = "linux")`. A change to either side must keep both building: `nix develop` for Linux, `nix develop .#windows` for Windows from Linux. On Linux, GStreamer is loaded with `dlopen` on first use, and D-Bus, X11, Wayland and PulseAudio are spoken directly, so Houki starts without any of them: never link a new system library. A missing service turns its feature off with a short message. Sessions are encrypted with a key from the Secret Service and never stored in plain text. `packaging/` holds the Nix package, AppImage and Windows cross-build.

## Strict Offline Rules

- **Never** contact live Discord endpoints or CDNs in tests, examples, benchmarks, or scripts. Use `--demo`, synthetic fixtures, in-memory HTTP transports, loopback sockets, and `FakeCapture`.
- **Never** read or modify saved user tokens, account stores, or live profile/settings directories in tests.
- **Never** log tokens, passwords, MFA tickets, keys, or session secrets.
- **Never** open visible windows in automated tests or screenshot examples (`WindowOptions { show: false, focus: false, .. }`).
- **Never** use the platform `discord-ipc` address, the session D-Bus or Spotify in tests. Pass `LocalOptions` with a directory of the test.
- **Never** open real microphones, speakers, cameras, or desktop capture sources in tests. Linux tests that need an X server, a bus or a sound server are `#[ignore]`; run them only against private ones, with `AAACORD_ALLOW_REAL_CAPTURE=1`.
- **Preserve `0.0 ms` idle CPU:** do not introduce polling loops or unbounded wakeup timers in idle UI states (the benchmark guardrail checks idle CPU over a 5 s settled window).

## Commands

Run `cargo` commands from inside `rust/`:

```powershell
# Format check
cargo fmt --all -- --check

# Clippy (default and offscreen shots feature)
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p aaacord --all-targets --features shots -- -D warnings

# Tests
cargo test --workspace
cargo test -p aaacord-video --all-features
```

Run packaging from the repository root (pass `-AllowDownload` if `.tools/dave-1.3.0/bin/libdave.dll` is not pre-placed):

```powershell
powershell -ExecutionPolicy Bypass -File rust/build.ps1
```
