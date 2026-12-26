# Cadvren

Cadvren is an offline, CPU-based video processing engine (`cadvren` CLI and Rust library), lossless archive format (`.cvr`), and optional native desktop app (`cadvren-studio`). It performs 2x upscaling, 2x frame interpolation, AV1 video export, and lossless decoded-frame archival without GPU requirements, AI model weights, or network calls. Dual-licensed under `MIT OR Apache-2.0`.

Automated CI is not configured for `v0.1.0`. This release is verified locally on Linux `x86_64` (AVX2); Windows and macOS builds remain unverified on target hardware. See [DISCLAIMER.md](DISCLAIMER.md) before production use.

## Capabilities and Pipeline Architecture

- **Ingest:** Reads `.y4m` directly without external tools, and standard containers (`.mp4`, `.mkv`, `.webm`) via a user-installed `ffmpeg` subprocess decoded to 8-bit planar YUV420. Relative paths starting with `-` or containing a protocol colon before the first separator are prefixed with `./`.
- **Static-tile gate:** Tracks unchanged 64x64 source tiles (including a complete 2-pixel halo) and reuses prior upscaled outputs directly while exporting a static-tile mask to downstream CVR encoding.
- **Structure-tensor lifting upscaler (2x):** Center-aligned 2x Catmull-Rom interpolation blended with integer Sobel/structure-tensor edge-tangent interpolation, bounded by a 3x3 local min/max anti-ringing clamp and an exact integer 2x2 cell-mean projection back to each source sample. Accelerated with AVX2/NEON kernels and scalar fallbacks.
- **Pyramidal optical-flow interpolation (2x):** Estimates motion at source resolution using a four-level integer Gaussian pyramid and inverse-compositional 8x8 patch refinement with forward/backward occlusion checking. Motion vectors are scaled directly into upscaled keyframes for midpoint warping. A normalized mean luma difference at or above `--cut-threshold` (default `0.15`) holds the preceding frame across a hard cut. Outputs exactly `2N` frames to preserve nominal constant-rate duration.
- **CVR v4 archive codec:** Reversible 5/3 lifting, temporal prediction against the previous reconstructed frame, split `LL`/detail Golomb-Rice coding (feature bit 3, `k_det = 255` zero-detail shorthand, `k = 255` all-zero tile shorthand via feature bit 2), raw fallback, slice-by-8 CRC32 validation, 30-frame keyframe seek index, parallel tile encoding, and optional encoded-audio Matroska passthrough (feature bit 1). Readers remain compatible with CVR v1-v3 and earlier v4 files. `--near-lossless` (feature bit 0) leaves `LL` and static source tiles untouched and applies dead-zone rounding (`delta in {8, 4, 2}`) to `LH`/`HL`/`HH` detail subbands only when reconstructed samples stay in `0..=255`, tile `MSE <= 0.8` (`PSNR >= 49.10 dB`), and byte length is strictly smaller than lossless.
- **Cooperative resource control:** Persistent bounded tile worker pool with zero-allocation processing hot loop, PI duty-cycle pacing (~2 ms batches with jitter backoff), lowered OS priority (`nice`/`SCHED_BATCH`/`ionice` on Linux, utility QoS on macOS, EcoQoS on Windows), and `eco` (25%), `balanced` (50%), and `turbo` (100%) presets. Memory is bounded by frame dimensions (256 MiB cap per frame), not clip duration.
- **AV1 export:** Probes external `ffmpeg` for `libsvtav1` first (CRF 35, `lookahead=8:hierarchical-levels=2:fast-decode=1`; preset 10 at >=4K with `lp=2` for `eco` and `lp=4` for `balanced`/`turbo`, or presets 12/10/8 below 4K), with a reported `libaom-av1` fallback. Compatible audio streams are copied from the input when available.

See [docs/FORMAT.md](docs/FORMAT.md) for the complete container specification.

## Verified Benchmarks (Linux `x86_64`)

Measured on AMD Ryzen 5 4600H (6 cores / 12 threads, AVX2), FFmpeg `8.0.1`, SVT-AV1 `v2.3.0`, `4` workers, synthetic 1080p30->4K `mixed-v2` (7,200 source frames). Raw sources: [M5-full-compute30.jsonl](docs/verification/M5-full-compute30.jsonl) and [M5-full-turbo-v2.jsonl](docs/verification/M5-full-turbo-v2.jsonl).

Note: `mixed-v2` exhibits `89.75%` static-tile skip, so throughput on continuously panning or grainy real-world footage is lower. `cvr30` used `--storage stream` (discarding output to stay within host free disk, so `full_four_minutes` is `false` and quality sampling was skipped). Disk-backed 7,200-frame `cvr`/`near`/`cvr60` and `eco`/`balanced` `4K60`/`av1` runs remain open in [docs/ROADMAP.md](docs/ROADMAP.md). Reference quality on 16 sampled keyframes vs. analytic 4K reference: Lanczos `28.55 dB / SSIM 0.9770`.

| Case | Preset | Output frames | Wall time | Compute + pacing | Encode / I/O | Input FPS | Output size | Engine RSS | Combined RSS | PSNR / SSIM |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `compute30` | `turbo` | 7,200 | 61.20 s | 38.33 s | 0.02 s | 117.65 fps | 89.58 GB raw | 36.1 MiB | 36.1 MiB | 27.79 dB / 0.9810 |
| `compute30` | `balanced` | 7,200 | 91.90 s | 68.71 s | 0.02 s | 78.35 fps | 89.58 GB raw | 36.1 MiB | 36.1 MiB | 27.79 dB / 0.9810 |
| `compute30` | `eco` | 7,200 | 153.49 s | 130.45 s | 0.02 s | 46.91 fps | 89.58 GB raw | 36.0 MiB | 36.0 MiB | 27.79 dB / 0.9810 |
| `cvr30` (`--storage stream`) | `turbo` | 7,200 | 148.72 s | 36.97 s | 89.31 s | 48.41 fps | 6.45 GB (13.9x vs raw) | 63.7 MiB | 63.7 MiB | Lossless (`D = 0`) |
| `compute60` | `turbo` | 14,400 | 169.65 s | 146.73 s | 0.02 s | 42.44 fps | 179.16 GB raw | 53.8 MiB | 53.8 MiB | 27.79 dB / 0.9810 |
| `av130` (`libsvtav1`) | `turbo` | 7,200 | 176.25 s | 61.10 s | 81.29 s | 40.85 fps | 22.87 MB | 36.2 MiB | 1.61 GiB | 27.79 dB / 0.9807 |
| `av160` (`libsvtav1`) | `turbo` | 14,400 | 407.04 s | 208.05 s | 166.97 s | 17.69 fps | 41.06 MB | 54.0 MiB | 1.61 GiB | 27.79 dB / 0.9805 |

### Upscaler Quality Checks (All Planes)

Short clips are not universal quality guarantees; `cadvren quality` normalizes dimensions to multiples of 4, area-downsamples by 2, reconstructs by 2, and reports FFmpeg PSNR and SSIM:

- `examples/cadvren-demo.mp4` (8 frames): Cadvren `31.22 dB / SSIM 0.9688` vs. Lanczos `29.12 dB / 0.9221` and bicubic `29.23 dB / 0.9281`.
- Synthetic `testsrc2` `640x360` (8 frames): Cadvren `33.74 dB / SSIM 0.9818` vs. Lanczos `31.67 dB / 0.9522` and bicubic `31.75 dB / 0.9552`.
- Analytic `mixed-v2` `192x128` (6 frames): Cadvren `26.12 dB / SSIM 0.9678` vs. Lanczos `26.84 dB / 0.9657`.

## Requirements and Build

- Rust `1.88` or newer (`rust-version` in [Cargo.toml](Cargo.toml)).
- Optional: `ffmpeg`, `ffprobe`, and `ffplay` (`libsvtav1` recommended; `libaom-av1` supported as fallback) for MP4/MKV/WebM input/output, `play`, `quality`, and Studio previews. `.y4m` and `.cvr` workflows run without FFmpeg.
- Optional graphical session (X11 or Wayland with OpenGL/glow support) for `cadvren-studio`.

```sh
cargo build --release --bin cadvren
cargo build --release --features gui --bin cadvren-studio
cargo test --release
cargo test --release --features gui --bin cadvren-studio
```

Release binaries are written to `target/release/cadvren` and `target/release/cadvren-studio` (with `.exe` on Windows). The CLI uses only `sha2`, `serde_json`, and `libc`; Studio adds `eframe` with `default-features = false` (`glow`, `x11`, `wayland`).

## CLI Usage

```sh
# MP4/MKV input and AV1 output; preserves compatible input audio by copying it.
cadvren enhance input.mp4 output.mkv --preset balanced --threads 2

# Individual operations; Y4M avoids an external codec.
cadvren upscale input.y4m upscaled.y4m --preset eco
cadvren interpolate input.y4m smooth.y4m --max-cpu 50 --cut-threshold 0.15

# Store and recover decoded video frame samples losslessly or near-losslessly.
cadvren encode input.mp4 archive.cvr --preset turbo
cadvren encode input.mp4 smaller.cvr --near-lossless --preset turbo
cadvren encode input.mp4 video-only.cvr --no-audio --preset turbo
cadvren decode archive.cvr restored.y4m --preset turbo
cadvren decode archive.cvr excerpt.y4m --start-frame 300 --frames 60 --preset turbo

# Playback, synthetic benchmark, quality check, and resumable benchmark matrix.
cadvren play output.mkv
cadvren bench --width 640 --height 360 --frames 10
cadvren quality examples/cadvren-demo.mp4 --frames 8
cadvren verify-bench --frames 12 --preset turbo --case compute30 --log benchmark-results.jsonl
cadvren verify-bench --full --preset all --case all --resume
```

### Commands

| Command | Description |
| --- | --- |
| `upscale INPUT OUTPUT` | Edge-directed 2x upscaling |
| `interpolate INPUT OUTPUT` | Motion-compensated 2x frame rate |
| `enhance INPUT OUTPUT` | 2x upscale and 2x interpolate |
| `encode INPUT OUTPUT` | Lossless (or `--near-lossless`) `.cvr` v4 archive |
| `decode INPUT OUTPUT` | Decode `.cvr` archive (v1-v4) |
| `play INPUT` | Play a regular media file with external `ffplay` |
| `bench` | Synthetic in-memory benchmark (`--width`, `--height`, `--frames`) |
| `quality INPUT` | Area-downsample/reconstruct PSNR and SSIM check (`--frames 1..60`, default `8`) |
| `verify-bench` | Resumable JSONL benchmark runner |

### Options

| Option | Commands | Description |
| --- | --- | --- |
| `--preset eco\|balanced\|turbo` | Processing, `encode`, `decode`, `verify-bench` | Duty-cycle pacing target (`25%`, `50%`, `100%`; default `balanced`) |
| `--max-cpu 1..100` | Processing, `encode`, `decode` | Override engine duty-cycle target |
| `--threads 1..64` | Processing, `encode`, `decode` | Persistent tile workers and derived FFmpeg thread cap (default `4`) |
| `--cut-threshold 0..1` | `interpolate`, `enhance` | Normalized luma MAD scene-cut threshold (default `0.15`) |
| `--near-lossless` | `encode` (or `.cvr` output) | Guarded `delta in {8, 4, 2}` CVR v4 encoding (`PSNR >= 49.10 dB`, strictly smaller than lossless) |
| `--audio` / `--no-audio` | Processing, `encode`, `decode` | Preserve passthrough audio (default) or omit audio |
| `--start-frame N` | `decode` | Start decoding at zero-based frame `N` using the keyframe seek index |
| `--frames N` | `decode`, `quality`, `verify-bench` | Limit decoded frame count, quality frame count, or calibration frame count |
| `--log PATH` | `verify-bench` | JSONL log output path (default `benchmark-results.jsonl`) |
| `--width N` / `--height N` | `bench`, `verify-bench` | Source frame dimensions |
| `--case NAME` | `verify-bench` | `compute30`, `cvr30`, `near30`, `av130`, `compute60`, `cvr60`, `av160`, or `all` |
| `--full` | `verify-bench` | Run full 7,200-frame `1920x1080` matrix with quality sampling |
| `--quality` | `verify-bench` | Enable sampled reference quality measurement on calibration runs |
| `--resume` | `verify-bench` | Skip rows already verified `pass` for the same binary SHA-256 and configuration |
| `--storage file\|stream` | `verify-bench` | Write archive to disk or discard output stream (not valid for AV1) |
| `--max-output-mib N` | `verify-bench` | Disk budget cap for file-backed benchmark outputs |

CLI output paths are overwritten; input and output must be distinct regular files. Sending `SIGINT` or `SIGTERM` cancels the active job cleanly through the async-signal-safe signal handler, terminates child `ffmpeg` processes, removes any newly created partial output file, and exits with status `130` (`SIGINT`) or `143` (`SIGTERM`).

## Desktop App (`cadvren-studio`)

Launch `target/release/cadvren-studio`. Drag video files onto the window or enter a path, choose a process (`enhance`, `upscale`, `interpolate`, `encode`, `decode`), output format, preset, and worker count, then start the queue. A demo clip is included at `examples/cadvren-demo.mp4`.

- Displays frame counts, FPS, scene cuts, static-tile reuse, ETA (when frame count is known), and on Linux both engine and combined process-tree CPU/RSS.
- Supports live **Duty %** adjustment and **Cancel** after the current frame.
- Refuses to overwrite existing output paths and stops the queue at the first failed or cancelled job.
- Choose **encode** before adding a job to default its extension to `.cvr` (other modes default to `.mkv`); update queued output paths manually if you switch process afterward.
- Select a job and click **Preview selected** (or scrub **Position (s)** and click **Inspect position**) to inspect input and output frames side by side via external FFmpeg. Preview frames are currently rendered at a fixed `480x270` raster before zoom scaling.

## Project Layout and Documentation

- [docs/FORMAT.md](docs/FORMAT.md) — CVR v1-v4 container specification
- [docs/ROADMAP.md](docs/ROADMAP.md) — Milestone status, full benchmarks, and open `v0.2.0`/`1.0` work
- [CHANGELOG.md](CHANGELOG.md) — Release history for `0.1.0`
- [DISCLAIMER.md](DISCLAIMER.md) — Technical, platform, resource, format, and legal boundaries
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) — Upstream notices for the 160 linked Linux `x86_64` GUI crates and embedded font
- [CONTRIBUTING.md](CONTRIBUTING.md) — Local development checks and contribution guidelines
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) — Community expectations
- [SECURITY.md](SECURITY.md) — Private vulnerability reporting policy
- [LICENSE-MIT](LICENSE-MIT) / [LICENSE-APACHE](LICENSE-APACHE) — Dual license texts
- [assets/fonts/README.md](assets/fonts/README.md) — Embedded `ProggyForever` font attribution

## Licenses and Attributions

- Cadvren is dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
- Studio embeds the MIT-licensed `ProggyForever` font ([assets/fonts/README.md](assets/fonts/README.md), [assets/fonts/LICENSE-ProggyForever.txt](assets/fonts/LICENSE-ProggyForever.txt)) instead of `eframe`'s bundled default fonts.
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [assets/upstream-licenses/](assets/upstream-licenses/) preserve upstream notices for all 160 linked Rust crates in the Linux `x86_64` `--features gui` build (audited in [M5-license-inventory.json](docs/verification/M5-license-inventory.json) and [M5-notice-sources.json](docs/verification/M5-notice-sources.json)). Windows and macOS transitive dependency graphs have not yet been audited.
- External `ffmpeg` and `ffplay` binaries (and codecs such as `libsvtav1` and `libaom-av1`) are not linked into Cadvren. They are invoked strictly as user-installed OS subprocesses under their own licenses.

## Disclaimers and Limitations

Cadvren `v0.1.0` is an alpha release provided as-is without warranty. Duty-cycle pacing is cooperative and does not cap external FFmpeg memory or CPU. `.cvr` preserves decoded 8-bit YUV420 samples, not the original compressed video bitstream. Windows and macOS paths are unverified on target hardware, and trademark/patent review has not been performed by counsel. Read [DISCLAIMER.md](DISCLAIMER.md) for full details.

## References and Prior Art

- **Sampling and projection:** C. E. Shannon (1949), *Communication in the Presence of Noise*, Proc. IRE.
- **Image gradients and structure tensor:** I. Sobel & G. Feldman (1968), *A 3x3 Isotropic Gradient Operator for Image Processing*; J. Bigun & G. H. Granlund (1987), *Optimal Orientation Detection of Linear Symmetry*, ICCV; W. Förstner & E. Gülch (1987), *A Fast Operator for Detection and Precise Location of Distinct Points, Corners and Centres of Circular Features*.
- **Interpolation and anti-ringing:** E. Catmull & R. Rom (1974), *A Class of Local Interpolating Splines*; C. E. Duchon (1979), *Lanczos Filtering in One and Two Dimensions*, J. Applied Meteorology.
- **Optical flow:** B. D. Lucas & T. Kanade (1981), *An Iterative Image Registration Technique with an Application to Stereo Vision*, IJCAI; S. Baker & I. Matthews (2004), *Lucas-Kanade 20 Years On: A Unifying Framework*, IJCV (inverse-compositional Gauss-Newton); T. Kroeger, R. Timofte, D. Dai, & L. Van Gool (2016), *Fast Optical Flow using Dense Inverse Search (DIS)*, ECCV.
- **Reversible wavelet lifting:** D. Le Gall & A. Tabatabai (1988), *Sub-band Coding of Digital Images Using Symmetric Short Kernel Filters and Arithmetic Coding Techniques*, ICASSP; A. R. Calderbank, I. Daubechies, W. Sweldens, & B.-L. Yeo (1998), *Wavelet Transforms that Map Integers to Integers*, Applied and Computational Harmonic Analysis; ISO/IEC 15444-1 (JPEG 2000 Part 1, reversible 5/3 transform).
- **Entropy coding and integrity:** S. W. Golomb (1966), *Run-Length Encodings*, IEEE Trans. Information Theory; R. F. Rice (1979), *Some Practical Universal Noiseless Coding Techniques*, JPL Publication 79-22; ISO 3309 / IEEE 802.3 CRC-32.
- **Video containers, external tools, and UI assets:** YUV4MPEG2 (Y4M, MJPEGTools specification); FFmpeg (<https://ffmpeg.org/>); SVT-AV1 (<https://gitlab.com/AOMediaCodec/SVT-AV1>, BSD-3-Clause Clear); `egui` / `eframe` (<https://github.com/emilk/egui>, MIT OR Apache-2.0); `ProggyForever` font ([assets/fonts/README.md](assets/fonts/README.md)).
