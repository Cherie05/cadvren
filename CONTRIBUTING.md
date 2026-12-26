# Contributing to Cadvren

Thank you for your interest in contributing. Cadvren is an offline, CPU-based video processing engine and desktop app dual-licensed under `MIT OR Apache-2.0`.

## Development setup

- Rust **1.88** or newer (see `rust-version` in `Cargo.toml`)
- Optional: `ffmpeg` and `ffprobe` (with `libsvtav1` or `libaom-av1`) for MP4/MKV/WebM tests and Studio preview

Automated CI is not configured for `v0.1.0`; run all checks locally on your machine before opening a pull request. The `v0.1.0` release is verified locally on Linux `x86_64`, while Windows and macOS builds remain unverified on target hardware.

```sh
cargo fmt --check
cargo clippy --all-targets --features gui -- -D warnings
cargo test --release
cargo test --release --features gui --bin cadvren-studio
cargo build --release --all-targets --features gui
```

## Guidelines

- **Offline & pure CPU:** Do not introduce network calls, telemetry, GPU-only paths, AI/ML model weights, or Python dependencies.
- **Licensing & patents:** Only introduce permissively licensed dependencies compatible with `MIT OR Apache-2.0` (no GPL/AGPL linkage). External `ffmpeg`/`ffplay` remain separate subprocesses only. Do not add rANS/ANS encoders.
- **Determinism & bounds:** Changes to upscaling, interpolation, or SIMD kernels must keep scalar fallbacks bit-identical across `--threads 1` and `--threads 4`, preserve the zero-allocation processing hot loop test, and respect the 256 MiB frame limit.
- **Container format:** Update [docs/FORMAT.md](docs/FORMAT.md) whenever CVR encoding or validation changes, and keep legacy v1–v3 readers working.
- **Tests:** Add targeted unit or integration tests for behavior changes and include the local verification output above in your pull request description.
- **No large artifacts or local paths:** Do not commit build outputs, generated videos, raw `cargo metadata` dumps, or logs containing local filesystem paths.

## Licensing of contributions

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Cadvren shall be dual-licensed under MIT and Apache-2.0, without any additional terms or conditions.
