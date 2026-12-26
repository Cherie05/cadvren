# Changelog

All notable changes to Cadvren are documented in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.2.0] - 2026-12-26

### Added
- Reusable parallel CVR v2–v4 tile decoder (`codec::Decoder`) indexing 5-byte tile spans sequentially with zero wire-format change and decoding `64x64` tiles across `TilePool` with stack tile buffers (zero per-frame heap allocation after warm-up).
- 64-bit buffered `BitsIn` Rice reader in `src/codec.rs` using `leading_zeros()` for unary runs while preserving exact bounds, extra-byte, and trailing-padding checks.
- Uniform-tile interior occlusion check in `src/flow.rs`: checks every interior motion-patch sub-block center alongside the 4 tile corners before taking the uniform bidirectional warp fast path.
- Behavior-based `svt_lp_param()` probe in `src/video_io.rs`: tests whether `libsvtav1` honors `level_of_parallelism=1` (`Level of Parallelism: 1`) instead of trusting exit code `0` (SVT-AV1 `v2.3.0` silently ignores `level_of_parallelism=1` and logs `Level of Parallelism: 5`, so `v0.2.0` selects `lp` on `v2.3.0` and switches automatically on newer builds).
- Unit and integration tests: `flow::tests::uniform_tile_detects_interior_occlusion`, `video_io::tests::stderr_tail_filters_svt_info_and_keeps_errors`, `video_io::tests::stderr_tail_caps_at_4096_bytes_including_long_single_line`, and `tests/cli.rs::mkv_24fps_aac_has_zero_monotonic_dts_warnings_when_ffmpeg_is_available`.

### Fixed & Optimized
- Parallel `1080p` grainy `lossless.cvr` decode (150 frames, 4 threads) improved from `8.468s` (`17.71 fps`) to `2.460s` (`60.99 fps`, `3.44x`), and `near.cvr` from `8.904s` (`16.85 fps`) to `2.150s` (`69.75 fps`, `4.14x`), with bit-exact SHA-256 parity against `v0.1.1` across `--threads 1`, `--threads 4`, and `--start-frame` seeking. Removed duplicate `Pacer` sleep in `decode_inner` so `TilePool`'s `Governor` is the sole decoder pacer.
- Filtered `Svt[info]:` banner lines out of `StderrTail` before applying the 4 KiB cap, and drained `Child::wait()` / `StderrTail` on `BrokenPipe` in `VideoWriter::frame` and `finish` so early FFmpeg muxer failures (e.g., `pcm_s16le` into `.webm`) report FFmpeg's real error instead of bare `Broken pipe (os error 32)`.
- Eliminated 24 fps Matroska `non monotonically increasing dts` warnings caused by negative AAC priming timestamps (`-0.021333s` at 48 kHz) by probing the first audio packet timestamp via `ffprobe` and applying `-itsoffset` when writing `.mkv` with copied audio at `seek == 0.0` (verified `16 -> 0` DTS warnings on 24 fps 48 kHz AAC `.mkv` with `start_time=0.000s`).

## [0.1.1] - 2026-12-26

### Added
- Native-resolution crop zoom in `cadvren preview_frame` (`src/preview.rs`) and `cadvren-studio` using `TextureOptions::NEAREST`, normalized `(pan_x, pan_y)` FOV matching between input and output, Pan X/Y sliders, drag-to-pan, loading indicator, and `"Output file not generated yet"` state.
- Zero-dependency OS ergonomics in `cadvren-studio`: `Browse...` file picker (`zenity`/`kdialog` on Linux, PowerShell `OpenFileDialog` on Windows, `osascript` on macOS), **Play** (`ffplay`) and **Open folder** (`xdg-open`/`explorer`/`open`) buttons in `src/system.rs`, bounded read-only system fallback font loading behind `ProggyForever` (<= 25 MiB budget), Enter-to-add with quote/whitespace trimming, `canonicalize()` deduplication, hover tooltips, and `Escape`/`Delete` shortcuts.
- Studio controls for `--cut-threshold` (`0.05..=0.50`, default `0.15` for `interpolate`/`enhance`) and `--start-frame` (for `decode`), `egui::ProgressBar`, status colors, empty-state copy, output file size on completion, conditional tile-reuse text (`upscale`/`enhance` only), **Clear completed**, and **Retry failed/cancelled** (with guarded **Delete partial & retry** for newly created failed outputs).
- Unit tests in `src/preview.rs` (`compute_crop` FOV parity, clamping, non-finite inputs, cap) and `src/studio.rs` (control synchronization, `Preset`/`Duty %` custom indicator, `clear_preview()`, `Cancelled`/`Failed`/retry lifecycle, `summarize_error()`, path normalization/dedup, and safe missing fallback font handling).

### Fixed
- Added `eframe::App::on_exit`, `Drop`, and `close_requested()` / `ViewportCommand::CancelClose` confirmation modal so closing Studio mid-job cancels cleanly and reaps child FFmpeg processes.
- Synchronized `Process`, `Output`, `Near-lossless CVR (>49 dB)`, and `Copy audio` invariants continuously (`encode` locked to `cvr`; `decode` disallows `cvr`; `near-lossless` disabled off `cvr`; `Copy audio` disabled on `y4m`; waiting non-custom job extensions update automatically).
- Added explicit `"Custom (based on <preset>)"` indicator when `Duty %` diverges from the selected preset default.
- Cleared stale `before`/`after` preview textures and bumped `preview_generation` in `clear_preview()` on `add()`, selection change, and `Remove`.
- Replaced untyped status strings with a structured `JobStatus` enum distinguishing `Cancelled` from `Failed`.
- Replaced overflowing horizontal rows and hardcoded `desired_width(550.0)` / `max_height(180.0)` with `horizontal_wrapped`, dynamic widths, and proportional queue scroll height.
- Added `summarize_error()` stripping `Svt[info]:` banners for truncated inline summaries while retaining full raw stderr in a collapsible scrollable **Details** drawer with **Copy error** (`ctx.copy_text`), and moved transient metadata/preview/picker warnings into separate dismissible notices.
- Displayed `"System CPU/RSS HUD: Linux only"` on non-Linux builds.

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

