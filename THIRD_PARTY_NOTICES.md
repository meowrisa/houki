# Third-Party Notices

This document summarizes third-party assets, vendored code, and optional runtime binaries used or packaged by Houki.

## Bundled Assets

### Twemoji 17.0.3

- **Location:** `assets/twemoji-17.0.3.zip` (bundled in release packages alongside `licenses/twemoji.txt`)
- **Upstream:** Twitter, Inc. and other contributors / [`jdecked/twemoji`](https://github.com/jdecked/twemoji)
- **License:** [CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/)

## Vendored Source Code

### `gpui_platform_windows` 0.3.0

- **Location:** `rust/vendor/gpui_platform_windows` (referenced via `[patch.crates-io]` in `rust/Cargo.toml`)
- **Upstream:** [`zed-industries/gpui`](https://github.com/zed-industries/gpui)
- **License:** Apache-2.0 (see `rust/vendor/gpui_platform_windows/LICENSE-APACHE`)
- **Modifications:** Modified locally for parked-idle Windows frame handling.

## Optional Downloaded Binaries (Not Committed)

### Discord `libdave` v1.3.0

- **Source:** Optionally downloaded and SHA-256 verified by `rust/build.ps1 -AllowDownload` from [`discord/libdave`](https://github.com/discord/libdave) (stored under gitignored `.tools/dave-1.3.0/`). Not committed to the repository.
- **Bundled license texts in release zips (`licenses/`):**
  - `libdave` (`licenses/libdave.txt`) — MIT
  - `boringssl` (`licenses/boringssl.txt`) — OpenSSL/ISC
  - `mlspp` (`licenses/mlspp.txt`) — BSD-2-Clause
  - `nlohmann-json` (`licenses/nlohmann-json.txt`) — MIT

## Rust Dependencies

Standard crates.io dependencies are declared in `rust/Cargo.toml` and locked in `rust/Cargo.lock` under their respective licenses.
