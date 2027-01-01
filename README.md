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

## Install and update

Choose a package from [Releases](https://github.com/meowrisa/houki/releases). Apart from the Nix build, Houki contacts GitHub at startup to check for a newer version, which you can turn off under Preferences > General. You choose when to install an update.

- **Windows installer** — Run `houki-<version>-win-x64-setup.exe`. It installs for your account under `%LOCALAPPDATA%\Programs\Houki` by default, adds a Start menu shortcut and offers a desktop shortcut. Updates run the installer silently in the same folder and restart Houki. Uninstalling keeps your settings and saved accounts in `%LOCALAPPDATA%\aaacord-rust-dev`.
- **Windows portable** — Extract `houki-<version>-win-x64.zip` into a writable folder and run `houki.exe`. Updates use the ZIP to replace the packaged files in that folder. The app stays portable.
- **Linux AppImage** — Make `houki-<version>-x86_64.AppImage` executable with `chmod +x` and run it. Keep it in a writable directory so Houki can replace the AppImage in place.
- **Nix** — Run `nix run github:meowrisa/houki`. Nix manages updates. This build never self-updates.

Before installing an update, Houki checks the download against `SHA256SUMS.txt` from the same release. This detects corruption and mismatched files. It does not protect against someone who controls the GitHub account or the release, who could replace a download and its checksum together. The builds are not code-signed, so Windows SmartScreen may warn when you run one.

## Build (Windows)

- Rust with edition 2024 support
- Visual Studio 2022 C++ Build Tools with CMake for `libopus`
- `assets/twemoji-17.0.3.zip` (included)
- `libdave.dll` v1.3.0 from Discord

For an offline build, extract the verified libdave archive to `.tools/dave-1.3.0/`. Keep `bin/libdave.dll` and `licenses/{libdave,boringssl,mlspp,nlohmann-json}`.

The installer also needs NSIS 3. Put `makensis.exe` on `PATH` or install NSIS in its default folder, or pass `-SkipInstaller`.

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
| `-SkipInstaller` | Build the folder and portable ZIP without NSIS. |
| `-SkipGuardrails` | Skip checks on startup, warm tab switches, idle CPU, and private memory. |
| `-StrictGuardrails` | Fail the build if a benchmark exceeds a limit. |
| `-OutputDirectory <path>` | Set the unpacked directory (default `rust/artifacts/houki/`). |

### Packaged output

The script fills the unpacked directory and creates:

- `rust/artifacts/houki-<version>-win-x64-setup.exe` (installer for one user)
- `rust/artifacts/houki-<version>-win-x64.zip` (portable)

Both contain:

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

`nix build .#windows` cross-compiles the Windows installer and portable ZIP into `result/` with LLVM-MinGW and Rust's `gnullvm` target. Releases still come from `rust/build.ps1` on Windows, which also runs the tests. After a GPUI update, regenerate shaders with `packaging/windows/compile-shaders.sh`.

## Usage

Houki prompts you to sign in if you have no saved account. Otherwise, it follows your startup settings.

```powershell
.\rust\artifacts\houki\houki.exe --demo   # offline demo
.\rust\artifacts\houki\houki.exe          # normal start
```

If the connection or a voice call drops, `connection.log` beside `workspace.json` records why. It holds no tokens, ids, names, addresses or message text.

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
