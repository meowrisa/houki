<p align="center">
  <img src="assets/houki.png" alt="Houki icon" width="96" />
</p>

<h1 align="center">Houki</h1>

<p align="center">
  A fast, native, Ripcord-inspired desktop client for Discord built with Rust and GPUI on Windows.
</p>

<p align="center">
  <img src="assets/preview.png" alt="Houki running on Windows" width="900" />
</p>

> **Warning:** Houki is an unofficial, third-party client. Using it violates Discord's Terms of Service and may lead to account restriction, suspension, or permanent ban. Read [`docs/warnings.md`](docs/warnings.md) before signing in.

## Overview

Houki is a lightweight, native Windows client for Discord written in Rust (edition 2024) using [GPUI](https://www.gpui.rs/) (D3D11 and DirectWrite) with no embedded web view. It includes an offline demo mode (`--demo`) so you can explore the interface, themes, and widgets without connecting to Discord.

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

- `rust/artifacts/houki-<version>-win-x64.zip` (currently `houki-0.11.0-dev-win-x64.zip`)

Archive contents:

- `houki.exe`
- `libdave.dll`
- `assets\twemoji-17.0.3.zip`
- `licenses\libdave.txt`
- `licenses\boringssl.txt`
- `licenses\mlspp.txt`
- `licenses\nlohmann-json.txt`
- `licenses\twemoji.txt`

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
