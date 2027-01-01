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

## Features

- Tabs, split panes, server groups, and favorites
- Markdown, threads, forums, pins, and search
- Attachments, voice memos, slash commands, emoji, GIFs, and stickers
- End-to-end encrypted voice, with push to talk, noise reduction, and a mixer
- Go Live: share a screen or window with sound, or watch several streams at once
- Rich presence, game invites, and Spotify listen along
- Multiple accounts, friends, and profiles
- Light and dark palettes, custom shortcuts, and notification sounds
- Add-ons such as a message logger and custom backgrounds

## Build (Windows)

- Rust with edition 2024 support
- Visual Studio 2022 C++ Build Tools with CMake for `libopus`
- `assets/twemoji-17.0.3.zip` (included)
- `libdave.dll` v1.3.0 from Discord

For an offline build, extract the verified libdave archive to `.tools/dave-1.3.0/`. Keep `bin/libdave.dll` and `licenses/{libdave,boringssl,mlspp,nlohmann-json}`.

Run either command from the repository root.

```powershell
# With libdave in place
powershell -ExecutionPolicy Bypass -File rust/build.ps1

# Download libdave if missing
powershell -ExecutionPolicy Bypass -File rust/build.ps1 -AllowDownload
```

The script looks for CMake in `CMAKE`, `PATH`, then Visual Studio Build Tools.

| Flag | Effect |
| --- | --- |
| `-AllowDownload` | Download libdave if missing and verify its SHA-256 checksum. |
| `-SkipTests` | Skip `cargo test --workspace`. |
| `-SkipBenchmark` | Skip `houki.exe --bench`. |
| `-SkipGuardrails` | Skip checks on startup, warm tab switches, idle CPU, and private memory. |
| `-StrictGuardrails` | Fail the build if a benchmark exceeds a limit. |
| `-OutputDirectory <path>` | Set the unpacked directory (default `rust/artifacts/houki/`). |

### Packaged output

`rust/artifacts/houki-<version>-win-x64.zip` contains:

- `houki.exe`
- `libdave.dll`
- `assets\twemoji-17.0.3.zip`
- `licenses\libdave.txt`
- `licenses\boringssl.txt`
- `licenses\mlspp.txt`
- `licenses\nlohmann-json.txt`
- `licenses\twemoji.txt`
- `licenses\discord-emoji.txt`

## Build (Linux)

Requires [Nix](https://nixos.org/download/) with flakes on x86_64 Linux.

```sh
nix run . -- --demo      # offline demo
nix run .                # normal start
```

### AppImage (glibc 2.35 or newer)

```sh
nix build .#appimage
cp -L result houki.AppImage
./houki.AppImage --demo
```

### Development

Start a shell, then run Cargo from `rust/`.

```sh
nix develop              # cargo run, cargo test --workspace
nix develop .#windows    # cargo build --release -p aaacord
```

`nix build .#windows` cross-compiles `result/houki-<version>-win-x64.zip` with LLVM-MinGW and Rust's `gnullvm` target. Releases still come from `rust/build.ps1` on Windows, which also runs the tests and benchmark. After a GPUI update, regenerate shaders with `packaging/windows/compile-shaders.sh`.

## Usage

Houki prompts you to sign in if you have no saved account. Otherwise, it follows your startup settings.

```powershell
.\rust\artifacts\houki\houki.exe --demo   # offline demo
.\rust\artifacts\houki\houki.exe          # normal start
```

If the connection or a voice call drops, `connection.log` beside `settings.json` records why. It holds no tokens, ids, names, addresses or message text.

### CLI flags

```text
houki [--demo] [--signin] [--gallery] [--bench]
      [--shot <shell|shell-light|compact|appearance|sidebar-filter|gallery|menu|dialog|popover|probe> <out.png>]
      [--light] [--palette NAME] [--size WxH]
```

- `--demo` — Open the offline demo.
- `--signin` — Open the sign-in window.
- `--gallery` — Open the widget gallery.
- `--bench` — Measure startup, tab switching, idle CPU, and memory use.
- `--shot <view> <out.png>` — Save a hidden window as a PNG. Requires `--features shots`.
- `--light` — Use light mode.
- `--palette NAME` — Choose `Relay`, `Catppuccin`, `TokyoNight`, `Nord`, `RosePine`, `Solarized`, or `Gruvbox`.
- `--size WxH` — Set the initial window size (minimum `200x150`).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for offline development, tests, linting, and packaging.

## Third-Party Notices & License

[Third-party notices](THIRD_PARTY_NOTICES.md) · [MIT license](LICENSE)
