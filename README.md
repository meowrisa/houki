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

## Install and update

Choose a package from [Releases](https://github.com/meowrisa/houki/releases). Apart from the Nix build, Houki contacts GitHub at startup to check for a newer version, which you can turn off under Preferences > General. You choose when to install an update.

- **Windows installer** — Run `houki-<version>-win-x64-setup.exe`. It installs for your account under `%LOCALAPPDATA%\Programs\Houki` by default, adds a Start menu shortcut and offers a desktop shortcut. Updates run the installer silently in the same folder and restart Houki. Uninstalling keeps your settings and saved accounts in `%LOCALAPPDATA%\aaacord-rust-dev`.
- **Windows portable** — Extract `houki-<version>-win-x64.zip` into a writable folder and run `houki.exe`. Updates use the ZIP to replace the packaged files in that folder. The app stays portable.
- **Linux AppImage** — Make `houki-<version>-x86_64.AppImage` executable with `chmod +x` and run it. Keep it in a writable directory so Houki can replace the AppImage in place.
- **Nix** — Run `nix run github:meowrisa/houki`. Nix manages updates. This build never self-updates.

Before installing an update, Houki checks the download against `SHA256SUMS.txt` from the same release. This detects corruption and mismatched files. It does not protect against someone who controls the GitHub account or the release, who could replace a download and its checksum together. The builds are not code-signed, so Windows SmartScreen may warn when you run one.

## Build (Windows)

### Prerequisites

- **Rust toolchain** supporting **edition 2024** (`resolver = "3"` in `rust/Cargo.toml`)
- **NSIS 3** for the installer. Put `makensis.exe` on `PATH` or install NSIS in its default Program Files directory. Omit this dependency with `-SkipInstaller`.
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
| `-SkipInstaller` | Build the unpacked folder and portable ZIP without running NSIS. |
| `-SkipGuardrails` | Skip benchmark guardrail checks (startup, warm tab switch, idle CPU, private memory). |
| `-StrictGuardrails` | Fail the build instead of warning if any benchmark guardrail is exceeded. |
| `-OutputDirectory <path>` | Output directory for the unpacked package (default: `rust/artifacts/houki`). |

### Packaged output

The script builds `houki.exe` in release mode, runs the workspace tests and optional benchmark, copies the unpacked build to `rust/artifacts/houki/` (or `-OutputDirectory`), and creates:

- `rust/artifacts/houki-<version>-win-x64-setup.exe` (per-user installer)
- `rust/artifacts/houki-<version>-win-x64.zip` (portable archive)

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

`nix build .#windows` cross-compiles the Windows installer and portable ZIP into `result/` using LLVM-MinGW and Rust's `gnullvm` target. Both contain the same payload as the native Windows build. The release workflow builds Windows packages with `rust/build.ps1`, runs the workspace tests and skips the benchmark. After a GPUI update, regenerate the precompiled shaders with `packaging/windows/compile-shaders.sh`.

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
