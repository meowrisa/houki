# Contributing

Thank you for your interest in Houki! Please read [`docs/warnings.md`](docs/warnings.md) before testing against any account.

## Offline Testing Only

All automated tests, benchmarks, screenshot examples, and CI checks must remain **strictly offline**:

- Use `--demo` mode, synthetic fixtures, in-memory HTTP transports, loopback sockets, and fake capture/audio backends (such as `aaacord-video`'s `fake` feature).
- **Never** connect tests or CI to live Discord endpoints or CDNs.
- **Never** read saved user tokens, account stores, or live profile directories in tests.
- **Never** capture real microphones, cameras, speakers, or desktop windows in tests.
- **Never** commit tokens, credentials, personal screenshots, or local paths.

## Development Workflow

Run `cargo` commands from inside the `rust/` directory (requires a Rust edition 2024 toolchain, VS 2022 C++ Build Tools, and CMake; packaging also needs NSIS 3):

On Linux, `nix develop` provides everything and the same `cargo` commands work. See the [README](README.md#build-linux).

### Formatting

```powershell
cargo fmt --all -- --check
```

### Linting (Clippy)

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p aaacord --all-targets --features shots -- -D warnings
```

### Tests

```powershell
cargo test --workspace
cargo test -p aaacord-video --all-features
```

### Packaging

Run from the repository root (add `-AllowDownload` if `.tools/dave-1.3.0/bin/libdave.dll` is not already present):

```powershell
powershell -ExecutionPolicy Bypass -File rust/build.ps1
```

Useful packaging flags include `-SkipTests`, `-SkipBenchmark`, `-SkipInstaller`, `-SkipGuardrails`, `-StrictGuardrails`, and `-OutputDirectory <path>`.
