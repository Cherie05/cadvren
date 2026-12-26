# Roadmap and Status

This tracks implementation status and measured verification results for Cadvren `0.2.0` on Linux `x86_64` (AMD Ryzen 5 4600H, 6 cores / 12 threads, AVX2, FFmpeg 8.0.1 with SVT-AV1 v2.3.0).

## Milestones

| Milestone | Status | Summary |
| --- | --- | --- |
| M1 — Encoder, priority & telemetry | PASS | Runtime `libsvtav1` detection with `libaom-av1` fallback, 4K preset/lookahead/hierarchy tuning (`lookahead=8:hierarchical-levels=2:fast-decode=1`), lowered child OS priority (`nice`/`ionice` on Linux, `BELOW_NORMAL_PRIORITY_CLASS` on Windows), `2N` frame duration parity, and process-tree CPU/RSS monitoring. |
| M2 — Pipeline order & tile pool | PASS | Source-resolution motion estimation with 2× vector scaling into upscaled keyframes, persistent bounded tile worker pool, zero-allocation hot-loop test at 1080p→4K, PI duty-cycle pacing with jitter backoff, and bit-identical 1- vs 4-worker output hashes. |
| M3 — Structure-tensor upscaler & SIMD | PASS | Center-aligned Catmull-Rom + Sobel/structure-tensor edge-tangent blend (90° tangent orientation fixed), 3×3 local range clamp, exact integer 2×2 cell-mean projection, 2-pixel static-tile halos, static-tile mask export, AVX2/NEON kernels + scalar fallback, and non-temporal streaming store hints. |
| M4 — Pyramidal IC flow & CVR v4 | PASS | 4-level integer Gaussian pyramid, inverse-compositional 8×8 patch flow, forward/backward occlusion check, sub-block SIMD bidirectional 4K warp, hard scene-cut holding, parallel CVR v4 encoder with slice-by-8 CRC32, split `LL`/detail Rice coding (feature bit 3), zero-drift guarded `delta ∈ {8,4,2}` near-lossless mode, optional Matroska audio passthrough, v1–v3 + legacy v4 read compatibility, and deterministic CVR fuzz tests. |
| M5 — Full 4-minute benchmark & launch | IN-PROGRESS | Full 7,200-frame 1080p30->4K benchmarks verified locally on Linux `x86_64` for `compute30` (`eco`/`balanced`/`turbo`), `cvr30` (streamed), `compute60`, `av130`, and `av160` (`turbo`), plus 60-frame calibrations and real-clip `cadvren-demo.mp4` CVR comparisons. Disk-backed 7,200-frame `cvr`/`near`/`cvr60`, `eco`/`balanced` `4K60`/`av1`, Windows/macOS target-hardware verification and license audits, signed installers, and legal/name clearance remain open. |

## Measured Benchmarks

### Full 4-minute (7,200-frame) 1080p30 → 4K `mixed-v2` runs (`4` workers, `89.75%` tile skip)

Historical provenance note: [M5-full-turbo-v2.jsonl](verification/M5-full-turbo-v2.jsonl) (`binary_sha256`: `a1f69140…16607`) and [M5-full-compute30.jsonl](verification/M5-full-compute30.jsonl) (`binary_sha256`: `d4e4ed08…b5d7`) were recorded on earlier binaries prior to post-M5 audit/hardening and P1 fixes. The final `v0.1.0` binary (`e7ccc502…11a5`) is verified separately in [v0.1.0-test-report.md](verification/v0.1.0-test-report.md) and [v0.1.0-build-manifest.json](verification/v0.1.0-build-manifest.json). Reference quality is measured on 16 sampled keyframes vs. analytic 4K reference (`Lanczos: 28.55 dB / SSIM 0.9770`).

| Case | Output frames | Wall time | Compute + pacing | Encode / I/O | Source gen | Input FPS | Output size | Engine RSS | Combined RSS | PSNR / SSIM |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `compute30` (`turbo`) | 7,200 | **61.20 s** | **38.33 s** | 0.02 s | 22.77 s | 117.65 fps | 89.58 GB raw | 36.1 MiB | 36.1 MiB | 27.79 dB / **0.9810** |
| `compute30` (`balanced`) | 7,200 | **91.90 s** | **68.71 s** | 0.02 s | 23.08 s | 78.35 fps | 89.58 GB raw | 36.1 MiB | 36.1 MiB | 27.79 dB / **0.9810** |
| `compute30` (`eco`) | 7,200 | **153.49 s** | **130.45 s** | 0.02 s | 22.94 s | 46.91 fps | 89.58 GB raw | 36.0 MiB | 36.0 MiB | 27.79 dB / **0.9810** |
| `cvr30` (`turbo`, `--storage stream`) | 7,200 | **148.72 s** | **36.97 s** | 89.31 s | 22.36 s | 48.41 fps | **6.45 GB** *(13.9× vs raw)* | 63.7 MiB | 63.7 MiB | Lossless (`D = 0`) |
| `compute60` (`turbo`) | 14,400 | **169.65 s** | **146.73 s** | 0.02 s | 22.79 s | 42.44 fps | 179.16 GB raw | 53.8 MiB | 53.8 MiB | 27.79 dB / **0.9810** |
| `av130` (`turbo`, `libsvtav1`) | 7,200 | **176.25 s** | **61.10 s** | 81.29 s | 33.70 s | 40.85 fps | **22.87 MB** | 36.2 MiB | **1.61 GiB** | 27.79 dB / **0.9807** |
| `av160` (`turbo`, `libsvtav1`) | 14,400 | **407.04 s** | **208.05 s** | 166.97 s | 31.82 s | 17.69 fps | **41.06 MB** | 54.0 MiB | **1.61 GiB** | 27.79 dB / **0.9805** |

*(Note: `cvr30 --storage stream` discards output to avoid exceeding the host's 9.1 GiB free disk, so sampled quality was skipped; `av130`/`av160` include CRF-35 AV1 coding loss and still beat Lanczos's SSIM of `0.9770`. `av160` detected 56 scene cuts; `av130`/`av160` combined RSS rose from `~1.2 GiB` in 60-frame clips to `1.61 GiB` over full 161/321-frame GOPs.)*

### 60-frame 1080p → 4K `mixed-v2` calibration — Before vs. After Tasks 1–4 (`turbo`, 4 workers, `64.04%` tile skip)

These are 60-frame calibrations (`source_time_offset_frames = 270`), **not** 7,200-frame runs.

| Case | Wall (before → after) | Compute (before → after) | Encode/I/O (before → after) | Output size (before → after) | Combined RSS (before → after) |
| --- | --- | --- | --- | --- | --- |
| `cvr30` | 5.65 s → **2.59 s** (`6.99 s` orig) | 0.69 s → **0.61 s** | 4.35 s → **1.36 s** (`0.82 s` pure codec) | 197.0 MB → **170.4 MB** (`-13.5%`) | 76.9 MiB → **63.0 MiB** |
| `near30` | 9.10 s → **4.25 s** (`10.19 s` orig) | 0.65 s → **0.61 s** | 7.84 s → **3.04 s** | 206.7 MB → **168.9 MB** (`-0.85%` vs new lossless, `53.54 dB`) | 76.9 MiB → **93.2 MiB** |
| `compute60` | 12.42 s → **3.29 s** | 11.81 s → **2.68 s** (`4.41×`) | 0.00 s → 0.00 s | — | 53.8 MiB → **53.8 MiB** |
| `cvr60` | 23.61 s → **6.29 s** (`3.75×`) | 11.75 s → **2.66 s** | 11.24 s → **3.02 s** | 368.1 MB → **326.6 MB** (`-11.3%`) | 88.9 MiB → **80.7 MiB** |
| `av130` | 6.80 s → **2.75 s** (`2.48×`) | 0.75 s → **0.82 s** | 5.36 s → **1.11 s** (`4.83×`) | 963 KiB → **795 KiB** (`-17.4%`) | 3.50 GiB → **1.22 GiB** (`2.87×` lower) |
| `av160` | 23.75 s → **5.94 s** (`4.00×`) | 12.77 s → **3.19 s** | 10.28 s → **1.99 s** (`5.17×`) | 1.25 MiB → **850 KiB** (`-32%`) | 4.07 GiB → **1.20 GiB** (`3.39×` lower) |

### CVR lossless vs. near-lossless on real footage (`examples/cadvren-demo.mp4`, 48 frames)

| Resolution | Raw Y4M | Lossless `.cvr` | Near-lossless `.cvr` | Reduction vs. lossless | PSNR (avg / min) | SSIM (all planes) |
| --- | --- | --- | --- | --- | --- | --- |
| `320×180` direct (`--no-audio`) | 4,147,532 B | **1,717,042 B** (`2.42×` vs raw, `PSNR = inf`) | **1,677,831 B** (`2.47×` vs raw) | `-2.28%` | **51.16 / 50.64 dB** | **0.9962** |
| `640×360` upscaled | 16,589,132 B | **4,796,751 B** (`3.46×` vs raw) | **4,530,851 B** (`3.66×` vs raw) | `-5.54%` | **51.83 / 50.74 dB** | **0.9958** |

### Upscaler quality checks (all planes)

Short fixtures are **not** universal quality guarantees:

- **`examples/cadvren-demo.mp4` (8 frames, area downsample/reconstruct):** Cadvren **31.22 dB / SSIM 0.9688** vs. Lanczos 29.12 dB / 0.9221 and bicubic 29.23 dB / 0.9281.
- **Synthetic `testsrc2` 640×360 (8 frames, area downsample/reconstruct):** Cadvren **33.74 dB / SSIM 0.9818** vs. Lanczos 31.67 dB / 0.9522 and bicubic 31.75 dB / 0.9552.
- **Analytic `mixed-v2` 192×128 (6 frames):** Fixing the 90° edge-tangent orientation bug lifted Cadvren from 24.58 dB / SSIM 0.9513 to **26.12 dB / SSIM 0.9678** vs. Lanczos 26.84 dB / SSIM 0.9657.
- **Analytic `mixed-v2` 96×64 (pre-fix historical log, [M5-quality-calibration.jsonl](verification/M5-quality-calibration.jsonl)):** 24.01 dB / SSIM 0.9429 vs. Lanczos 26.59 dB / SSIM 0.9625.

## Remaining Work

| Area | Remaining items |
| --- | --- |
| Full 4-minute matrix & CVR ratio | Run disk-backed 7,200-frame `cvr`/`near`/`cvr60` and `eco`/`balanced` `4K60`/`av1` runs on a host with ≥25 GiB free disk; explore multi-level 5/3 lifting or DPCM on `LL` if larger near-lossless reductions are desired at `PSNR > 49 dB`. |
| Cross-platform verification & packaging | Automated CI is not configured in `v0.2.0`; verification is local on Linux `x86_64`. Verify Windows (including EcoQoS compilation, `SetConsoleCtrlHandler`, PowerShell file picker, and `explorer`) and macOS (`ARM64` NEON, `QOS_CLASS_UTILITY`, `osascript` picker, `open`, `--features gui`) on target hardware; audit Windows and macOS transitive dependency licenses; produce signed release installers. |
| Quality & fuzzing | Evaluate on broad real-world video clips; expand CVR fuzzing into a continuous `cargo-fuzz` target alongside the existing deterministic `tests/cvr_fuzz.rs` and `codec.rs` fuzz unit tests. |
| Completed in `v0.2.0` | Parallel CVR v2–v4 tile decode with buffered 64-bit `BitsIn` reader (`3.44×` lossless / `4.14×` near-lossless speedup on 1080p grain), interior motion-patch occlusion check on `flow.rs`'s uniform-motion fast path, `Svt[info]:` filtering + `BrokenPipe` stderr draining + behavior-based `svt_lp_param()` probe, and 24 fps MKV negative audio timestamp hygiene (`-itsoffset`). |
| Future polish | Evaluate optional CJK fallback font coverage (`NotoSansCJK` exceeds lean startup budget) and light-mode/theme customization; validate interior occlusion check on real fast-motion footage. |
| Legal & launch | Complete independent trademark, domain, `crates.io`, and patent/legal review before a `1.0` release. |
