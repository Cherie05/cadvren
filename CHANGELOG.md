# Changelog

All notable changes to Cadvren are documented in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.1.0] - 2026-12-26

### Added
- Offline CPU video engine (`cadvren` CLI and Rust library) with `upscale`, `interpolate`, `enhance`, `encode`, `decode`, `play`, `bench`, `quality`, and `verify-bench` commands.
- Center-aligned 2x Catmull-Rom + Sobel/structure-tensor edge-tangent upscaling with 3x3 local anti-ringing clamp, exact integer 2x2 cell-mean projection, 2-pixel static-tile halos, and AVX2/NEON kernels with scalar fallback.
- Four-level integer Gaussian pyramid with inverse-compositional 8x8 patch optical flow, forward/backward occlusion checks, hard scene-cut holding, and exact `2N` output frame parity.
- Persistent bounded tile worker pool with zero-allocation processing hot loop, PI duty-cycle pacing, jitter backoff, and lowered OS priority for workers and child FFmpeg processes.
- CVR v4 container format with reversible 5/3 lifting, Rice coding, all-zero tile shorthand (`k = 255`, feature bit 2), split `LL`/detail Rice coding (feature bit 3), guarded `delta in {8, 4, 2}` near-lossless mode, optional Matroska audio packet passthrough, CRC32 validation, keyframe seek index, and v1-v3 backward read compatibility.
- Optional native desktop app (`cadvren-studio`, `--features gui`) using `eframe` with embedded MIT-licensed `ProggyForever` font, drag-and-drop queue, live duty control, cancellation, scrubbable side-by-side frame inspector, cached media frame-count reuse, and Linux process-tree CPU/RSS HUD.
- Runtime `libsvtav1` encoder detection with `libaom-av1` fallback and audio stream copying for MP4/MKV/WebM.
- Dual `MIT OR Apache-2.0` license, `DISCLAIMER.md`, and `THIRD_PARTY_NOTICES.md` covering the 160 linked Linux `x86_64` GUI crates.

### Security & Hardening
- Validated regular-file input on `cadvren play` and guarded relative FFmpeg/ffprobe/ffplay paths starting with `-` or containing protocol colons (`:`).
- Reused the `0o600` temporary file handle directly when recovering CVR v4 audio, restricted the `quality` temp workspace directory to `0o700` on Unix, and added `AtomicU64` sequence counters with collision retries on temporary files and directories.
- Captured FFmpeg stderr on a background drain thread capped at the last 4 KiB (`StderrTail`) in `src/video_io.rs` to report diagnostics without pipe deadlocks.
- Added async-signal-safe `SIGINT`/`SIGTERM` (and Windows console-control) cancellation in `src/system.rs`, wired into CLI runs to terminate child FFmpeg processes immediately, remove newly created partial outputs, and exit with `130`/`143`.
- Bounded Studio metadata probes (FIFO, 1 active thread) and coalesced concurrent preview extractions (max 2 active threads).
- Replaced `O(n)` index boundary scan with `entries.last()`, used `checked_add` in `tiles::Output`, hoisted CPU feature detection out of SIMD chunk loops, and added `SAFETY:` comments across `unsafe` blocks.
- Changed `verify-bench` default log path from `docs/verification/benchmark-results.jsonl` to `benchmark-results.jsonl`.
- Added deterministic CVR v1-v4 truncation/mutation/oversized-header fuzz integration test (`tests/cvr_fuzz.rs`), Rice tile fuzz/reference-equality unit test, `decode_tile_split` / zero-byte-tie tests, `Pacer`/`Governor` tests, Studio queue tests, default cut-threshold test, and near-lossless decode message test.
- Added best-effort Windows thread EcoQoS (`SetThreadInformation` / `ThreadPowerThrottling`) for background workers (unverified on Windows target hardware).

### Fixed & Optimized
- Fixed swapped 90-degree edge-tangent averaging orientation in `src/scale.rs` (when `jxx > jyy`, blend along the vertical tangent rather than horizontally), lifting analytic `mixed-v2` 192x128 from 24.58 dB / SSIM 0.9513 to 26.12 dB / SSIM 0.9678 (above Lanczos's SSIM of 0.9657) and `testsrc2` to 33.74 dB / SSIM 0.9818.
- Replaced bit-by-bit CVR Rice encoding with a 64-bit buffered writer, added CVR v4 feature bit 3 split `LL`/detail Rice coding (with `k_det = 255` zero-detail shorthand), parallelized tile encoding with pre-allocated per-tile buffers and static-mask propagation, and eliminated redundant lossless frame copies (`cvr30` encode `5.72 s -> 1.36 s` total / `0.82 s` pure codec; lossless size `197.0 MB -> 170.4 MB`).
- Fixed `near30` static-tile quantization drift by retaining `prev_reconstructed` on unchanged source tiles and only quantizing `LH`/`HL`/`HH` detail subbands (`delta in {8, 4, 2}` guarded by `MSE <= 0.8` / `PSNR >= 49.10 dB` and strict `near_len < lossless_len`), fixing `206.7 MB -> 168.9 MB` (`53.54 dB`) and `7.84 s -> 3.04 s` encode on 60-frame 1080p->4K `mixed-v2`.
- Upgraded CRC32 to pure-Rust table-based slice-by-8 (`src/lib.rs`).
- Optimized `src/flow.rs` and `src/simd.rs` with static luma tile copying, SIMD `avg_u8` zero-MV blending, stack-cached local motion grids, and sub-block SIMD bidirectional warping (`sample_bilinear_single` / `blend_bilinear`), cutting 60-frame 1080p->4K `compute60` compute from `11.81 s -> 2.68 s` (`4.41x`) and `cvr60` wall time from `23.61 s -> 6.29 s` (`3.75x`).
- Tuned `libsvtav1` in `src/video_io.rs` with `lookahead=8:hierarchical-levels=2:fast-decode=1` and 4K preset/thread mapping (`preset=10`, `lp=2` for `eco`, `lp=4` for `balanced`/`turbo`), cutting 4K `av130` combined RSS `3.50 GiB -> 1.22 GiB` (`6.80 s -> 2.75 s`) and `av160` combined RSS `4.07 GiB -> 1.20 GiB` (`23.75 s -> 5.94 s`).
- Lowered default `--cut-threshold` from `0.35` to `0.15` to match normalized luma MAD on real hard cuts without false-triggering fast motion.
- Updated `cadvren decode` summary stderr to report `"near-lossless"` when CVR v4 feature bit 0 is set instead of always printing `"lossless"`.

