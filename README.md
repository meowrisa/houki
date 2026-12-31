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

Houki is a lightweight, native client for Discord written in Rust (edition 2024) using [GPUI](https://www.gpui.rs/) with no embedded web view. Windows is the main platform. [Linux](#linux-support) has the same features, given the right desktop services. It includes an offline demo mode (`--demo`) so you can explore the interface, themes, and widgets without connecting to Discord.

Enable **Preferences → Appearance → Transparent backgrounds** to see the desktop through the main window. This is off by default and works with or without a wallpaper. It requires desktop compositing on Windows, X11, or Wayland.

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

- `rust/artifacts/houki-<version>-win-x64.zip` (currently `houki-0.1.0-win-x64.zip`)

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

### Linux support

Linux has the same features as Windows. Some of them rely on parts of the desktop:

| Feature | Needs |
| --- | --- |
| Saved sign-in | A Secret Service keyring: GNOME Keyring, KWallet or KeePassXC. Without one, sign in again each time |
| Video playback, Go Live | GStreamer 1.x with the base, good, bad, ugly and libav plugins. The Nix package includes them |
| Go Live on Wayland | `xdg-desktop-portal` with a backend for your desktop, PipeWire and its GStreamer plugin |
| Choosing audio devices, stream sound | PipeWire (`pipewire-pulse`) or PulseAudio. Otherwise ALSA's default device is used |
| Push to talk in the background | X11, or a Wayland desktop with the GlobalShortcuts portal. While Houki is focused it always works |
| Tray icon | A StatusNotifier tray. GNOME needs the AppIndicator extension |

Wayland does not let an app keep its windows on top or hide them in the tray, so those options are not shown there, and closing to the tray minimizes instead.

Settings are kept in `~/.config/houki`.

The AppImage takes Vulkan, ALSA, fontconfig, xkbcommon and the X11 or Wayland libraries from the system, which desktop installs already have, and GStreamer the first time something plays. Ubuntu 22.04's software Vulkan driver shows an empty window; Ubuntu 24.04's works.

## Screen shares

**Watch** on someone who is sharing opens the stream view, and up to four streams play there at once: one large, the rest in a strip below. Click a tile to make it the large one, or press **G** to show them all the same size. Each stream has its own volume, mute and stop.

## Rich presence

Sharing is off until you turn it on in **Preferences > Privacy**:

- **Share activity from games and apps** lets games and apps that support Discord connect to Houki, and lets you join games you are invited to.
- **Detect running games** shows known games that report nothing themselves. Houki downloads Discord's list of games once a week for this.
- **Share Spotify** shows the song playing in the Spotify app, so friends can listen along.

Invite cards in chat, **Ask to join** and **Listen along** work from messages and profiles. Listening along uses the Spotify app on this computer. If it is closed, Houki uses the Spotify account linked to your Discord account, which needs Premium. Nothing is shared while you are invisible.

If Discord's own app is running too, games connect to whichever of the two started first.

Not supported: activities inside Discord (embedded games), spectating, and pages in the browser that connect to Discord.

## Usage

Run offline in demo mode (opens no network connections):

```powershell
.\rust\artifacts\houki\houki.exe --demo
```

Run normally (opens sign-in if no account is saved, or connects according to your settings):

```powershell
.\rust\artifacts\houki\houki.exe
```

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
