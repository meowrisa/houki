<p align="center">
  <img src="assets/houki.png" alt="Houki icon" width="96" />
</p>

<h1 align="center">Houki</h1>

<p align="center">
  A fast, native, <a href="https://cancel.fm/ripcord/">Ripcord</a>-inspired desktop client for Discord built with Rust and GPUI for Windows and Linux.
</p>

<p align="center">
  <img src="assets/preview.png" alt="Houki running on Windows" width="900" />
</p>

> **Warning:** Houki is an unofficial, third-party client. Using it violates Discord's Terms of Service and may lead to account restriction, suspension, or permanent ban. Read [`docs/warnings.md`](docs/warnings.md) before signing in.

## Overview

Houki is a lightweight, native client for Discord written in Rust. 

## Build (Windows)

### Prerequisites

- **Rust toolchain** supporting **edition 2024** (`resolver = "3"` in `rust/Cargo.toml`)
- **Visual Studio 2022 C++ Build Tools** with **CMake** (used to build `libopus` via `opusic-sys`)
  - Note: `rust/build.ps1` automatically checks the standard VS 2022 Build Tools CMake path if `CMAKE` is not already set.
- **`libdave.dll` v1.3.0** (Discord's official DAVE binary, loaded dynamically by `aaacord-voice`):
  - Either pass `-AllowDownload` to `rust/build.ps1` to download and SHA-256 verify `discord/libdave` v1.3.0 automatically, **or**
  - Pre-place the verified archive contents at `.tools/dave-1.3.0/` (containing `bin/libdave.dll` and `licenses/{libdave,boringssl,mlspp,nlohmann-json}`) for offline builds.
- **Twemoji archive** at `assets/twemoji-17.0.3.zip` (bundled into the package for emoji rendering).

### Packaging command

Run from the repository root:

```powershell
powershell -ExecutionPolicy Bypass -File rust/build.ps1
```

If `.tools/dave-1.3.0/bin/libdave.dll` is not already present, include `-AllowDownload`:

```powershell
powershell -ExecutionPolicy Bypass -File rust/build.ps1 -AllowDownload
```

Available flags in `rust/build.ps1`:

| Flag | Description |
| --- | --- |
| `-AllowDownload` | Download and checksum-verify `discord/libdave` v1.3.0 if missing (offline by default). |
| `-SkipTests` | Skip `cargo test --workspace`. |
| `-SkipBenchmark` | Skip running the packaged `houki.exe --bench` smoke benchmark. |
| `-SkipGuardrails` | Skip benchmark guardrail checks (startup, warm tab switch, idle CPU, private memory). |
| `-StrictGuardrails` | Fail the build instead of warning if any benchmark guardrail is exceeded. |
| `-OutputDirectory <path>` | Output directory for the unpacked package (default: `rust/artifacts/houki`). |

### Packaged output

The script builds `houki.exe` in release mode, runs the workspace tests and optional benchmark, copies the unpacked build to `rust/artifacts/houki/` (or `-OutputDirectory`), and creates:

- `rust/artifacts/houki-<version>-win-x64.zip` (currently `houki-0.2.0-win-x64.zip`)

Archive contents:

- `houki.exe`
- `libdave.dll`
- `assets\twemoji-17.0.3.zip`
- `licenses\libdave.txt`
- `licenses\boringssl.txt`
- `licenses\mlspp.txt`
- `licenses\nlohmann-json.txt`
- `licenses\twemoji.txt`

## Build (Linux)

Needs [Nix](https://nixos.org/download/) with flakes on x86_64 Linux.

Build and run with Nix:

```sh
nix run . -- --demo      # offline demo
nix run .                # normal start
```

Or build an AppImage for other distributions (glibc 2.35 or newer) and run it:

```sh
nix build .#appimage
cp -L result houki.AppImage
./houki.AppImage --demo
```

For incremental work, run `cargo` from `rust/` inside a dev shell:

```sh
nix develop              # cargo run, cargo test --workspace
nix develop .#windows    # cargo build --release -p aaacord, for Windows
```

`nix build .#windows` cross-compiles `result/houki-<version>-win-x64.zip`. It uses LLVM-MinGW and Rust's `gnullvm` target instead of MSVC, and packs the same files as `rust/build.ps1`. Releases still come from `rust/build.ps1` on Windows, which also runs the tests and the benchmark. After a GPUI update, regenerate the precompiled shaders with `packaging/windows/compile-shaders.sh`.

## Usage

Run offline in demo mode (opens no network connections):

```powershell
.\rust\artifacts\houki\houki.exe --demo
```

Run normally (opens sign-in if no account is saved, or connects according to your settings):

```powershell
.\rust\artifacts\houki\houki.exe
```

### Sound packs

In **Preferences → Notifications → Sounds**, pick Houki (the default), Radio, Blip, Messenger or Wood and chimes. Test sounds before clicking **Apply**. Individual choices take priority, and a **Call sounds** choice is used for both incoming and outgoing calls. **Reset overrides** returns them to the selected pack. Message alerts and previews stop after 10 seconds, call sounds after 5 minutes.

Click **Open folder** to add your own packs. The folder is beside `workspace.json` at `%LOCALAPPDATA%\aaacord-rust-dev\sounds` on Windows or `~/.config/houki/sounds` on Linux (`$XDG_CONFIG_HOME/houki/sounds` if set). Make one subfolder per pack, or drop WAVs directly in the folder for **My sounds**. Click **Refresh** to update the list. Pack folders and WAVs can be symlinks or junctions. A folder named like a built-in entry is listed with **(folder)** after its name.

Use `ping.wav`, `mention.wav`, `join.wav`, `leave.wav`, `disconnect.wav`, `mute.wav`, `unmute.wav`, `deafen.wav`, `undeafen.wav`, `incoming.wav` and `outgoing.wav`. Case doesn’t matter. WAV only, up to 32 MiB per file, with 8/16/24/32-bit PCM or 32-bit float audio. Convert MP3 and OGG first.

Missing or unreadable overrides fall back to the pack. For missing, oversized or unreadable pack files, Houki tries mention → ping, disconnect → leave, outgoing → incoming, deafen → mute and undeafen → unmute, then plays the original Houki sound for that event.

### CLI flags

```text
houki [--demo] [--signin] [--gallery] [--bench]
      [--shot <shell|shell-light|compact|appearance|sidebar-filter|gallery|menu|dialog|popover|probe> <out.png>]
      [--light] [--palette NAME] [--size WxH]
```

- `--demo` — launch the strictly offline demo workspace.
- `--signin` — open the sign-in window on startup.
- `--gallery` — open the widget gallery.
- `--bench` — run the startup, tab-switch, idle CPU, and memory benchmark.
- `--shot <view> <out.png>` — render a view in a hidden window and save a PNG (requires building with `--features shots`).
- `--light` — override the light theme setting.
- `--palette NAME` — override the color palette (`Relay`, `Catppuccin`, `TokyoNight`, `Nord`, `RosePine`, `Solarized`, `Gruvbox`).
- `--size WxH` — override the initial window size (minimum `200x150`).

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for offline-only development, test, lint, and packaging commands.

## Third-Party Notices & License

Third-party attributions and bundled component licenses are listed in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

Project license: [MIT](LICENSE).
