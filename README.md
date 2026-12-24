# Cadvren

Cadvren is an offline, CPU-based video engine and native desktop app. It upscales, creates intermediate frames, exports AV1 video, and archives video frames losslessly. The CLI and Studio use the same Rust engine. Standard video formats and Studio previews use a separately installed FFmpeg; processing does not use an AI model or make network calls.

## Build

Install a current stable Rust toolchain. FFmpeg with `libsvtav1` (or fallback `libaom-av1`) is required for MP4/MKV/WebM input or output; Y4M and CVR work without it.

```sh
cargo build --release --bin cadvren
cargo build --release --features gui --bin cadvren-studio
cargo test
```

The executables are `target/release/cadvren` and `target/release/cadvren-studio` (with `.exe` on Windows). The CLI uses the Rust standard library plus `libc` for OS scheduling hooks; the optional Studio uses `eframe`. The first Studio build downloads GUI dependencies. A graphical session and display rendering support are needed to run it.

## Desktop

Run `target/release/cadvren-studio`. Drag videos onto the window or enter a path, select a process and preset, and start the queue. A generated test clip is included at `examples/cadvren-demo.mp4`. The app processes jobs in the background and shows frame counts, throughput, scene cuts and an estimated time remaining when the input reports its frame count. On Linux, the Studio also shows its own CPU and memory use; the HUD shows both the engine and the combined total including descendant FFmpeg processes. You can change the duty-cycle setting while a job runs or cancel it after the current frame. Select a job and choose **Preview selected** to load its first input and output frames side by side; use the zoom slider to inspect them. Preview uses the external FFmpeg executable. Output paths are editable, and Studio refuses to start if an output already exists.

Choose **encode** before adding a file to default to a `.cvr` archive; the default for other modes is `.mkv`. If you change the process after adding jobs, update their output paths as needed. An error may leave a partial output; remove or rename it before retrying. The queue stops at the first failed or cancelled job.

## Command line

```sh
# MP4/MKV input and AV1 output; preserves compatible input audio by copying it.
cadvren enhance input.mp4 output.mkv --preset balanced --threads 2

# Individual operations; Y4M avoids an external codec.
cadvren upscale input.y4m upscaled.y4m --preset eco
cadvren interpolate input.y4m smooth.y4m --max-cpu 50

# Store and recover video frame samples losslessly.
cadvren encode input.mp4 archive.cvr --preset turbo
cadvren encode input.mp4 smaller.cvr --near-lossless --preset turbo
cadvren encode input.mp4 video-only.cvr --no-audio --preset turbo
cadvren decode archive.cvr restored.y4m --preset turbo
cadvren decode archive.cvr excerpt.y4m --start-frame 300 --preset turbo

# Playback with external ffplay, synthetic benchmarks, and quality checks.
cadvren play output.mkv
cadvren bench --width 640 --height 360 --frames 10
cadvren quality examples/cadvren-demo.mp4 --frames 8
cadvren verify-bench --frames 12 --preset turbo --case compute30 --log benchmark-results.jsonl
```

Run `cadvren --help` for options (including `--frames N` to limit `decode` excerpts or `verify-bench` calibration runs, and `--log PATH` for `verify-bench` JSONL output, defaulting to `benchmark-results.jsonl`). Paths supplied to CLI output are overwritten. Input and output must be different files. Input must be a regular file. Invalid input or interrupted processing can leave a partial output.

FFmpeg input is decoded to 8-bit YUV420 before processing, so a `.cvr` made from a compressed source preserves those **decoded** samples, not the original compressed video bitstream. Version 4 can separately preserve the original encoded audio packets. `.cvr` decode to Y4M preserves the archived samples exactly; decode to MP4/MKV/WebM re-encodes them as lossy AV1. Export copies audio from the original when available; the destination container must support its audio codec. Other tracks, metadata and variable frame timings are not preserved. AV1 export probes for `libsvtav1` first (CRF 35, `lookahead=8:hierarchical-levels=2:fast-decode=1`; preset 10 at ≥4K with `lp=2` for eco and `lp=4` for balanced/turbo, or presets 12/10/8 below 4K), with a reported `libaom-av1` fallback. Child processes run at lower OS priority; Linux also requests idle I/O priority. FFmpeg and its codecs have their own licensing terms.

## Algorithms and controls

- **Upscale:** center-aligned 2× Catmull-Rom interpolation blended with integer Sobel/structure-tensor edge-tangent interpolation. A 3×3 min/max clamp bounds ringing; an integer residual projection makes each output 2×2 cell sum exactly four times its source sample. Unchanged 64×64 tiles are reused only when the complete two-pixel halo is unchanged. AVX2/NEON kernels accelerate cubic sampling and the static gate; aligned output rows use non-temporal store hints and a completion fence. These hints do not guarantee L3 isolation.
- **Interpolation:** motion is estimated on a four-level source-resolution integer Gaussian pyramid. Coarse tile seeds initialize inverse-compositional patch refinement; bilinear interpolation of the patch grid gives dense vectors. Forward/backward consistency selects an unoccluded frame instead of blending inconsistent vectors. Enlarged keyframes are computed once, and motion is scaled for direct high-resolution midpoint warping. A mean luma difference at/above `--cut-threshold` (default 0.35) holds the preceding frame across a hard cut. Exactly `2N` output frames preserve nominal constant-rate video duration. Complex motion, disocclusion and illumination changes still need broad real-video validation.
- **CVR:** v4 uses reversible 5/3 tile lifting, temporal prediction, split `LL`/detail Rice coding (feature bit 3, `k_det = 255` zero-detail shorthand), raw fallback, slice-by-8 CRC32, keyframe seeking, optional encoded-audio chunks, and parallel tile encoding with static-mask skipping. V1/v2/v3 and earlier v4 remain readable. Lossless is the default. `--near-lossless` leaves `LL` and unchanged source tiles untouched, applying dead-zone rounding (`delta ∈ {8, 4, 2}`) only to `LH`/`HL`/`HH` detail subbands when the reconstructed tile passes `MSE <= 0.8` (`PSNR >= 49.10 dB`) and is no larger than lossless. On `examples/cadvren-demo.mp4` (48 frames), lossless CVR achieved `2.42×` vs. raw direct (`3.46×` upscaled to `640×360`), and near-lossless reduced size further by `-2.28%` (`51.16 dB`) direct and `-5.54%` (`51.83 dB`) upscaled; on 60-frame 1080p→4K `mixed-v2`, lossless dropped `197.0 MB → 170.4 MB` and near-lossless measured `168.9 MB` (`53.54 dB`). See [the format](docs/FORMAT.md).
- **Resource control:** `eco`, `balanced` and `turbo` select 25%, 50% and 100% engine duty-cycle targets; `--max-cpu` overrides this. Processing workers use PI pacing at tile batches (~2 ms active work), lower background priority, and reduce their budget after scheduling jitter. Archive encoding/decoding still uses frame pacing. It is not a hard OS CPU quota or thermal governor, and it does not throttle FFmpeg. `--threads` controls persistent Cadvren tile workers and derives an FFmpeg thread cap. Eco/balanced reserve at least two logical CPUs on machines with four or more. Total CPU, memory, FFmpeg's internal threads and desktop smoothness are not guaranteed.
- **Memory and disk:** memory is bounded by frame dimensions, not clip duration; source and output frames are capped at 256 MiB each. Several frames and codec buffers can be in memory at once. Y4M is large and CVR size varies with content. Check available disk space before long jobs.

The `quality` command normalizes a short reference to dimensions divisible by four, area-downsamples it, reconstructs it with Cadvren/Lanczos/bicubic, and reports all-plane PSNR and SSIM through external FFmpeg. It uses temporary files and removes them on completion. Recorded full 4-minute (7,200-frame) 1080p30→4K `turbo` benchmarks (`compute30`: 61.20 s wall / 36.1 MiB RSS; streamed `cvr30`: 148.72 s / 6.45 GB / 63.7 MiB RSS; `compute60`: 169.65 s / 53.8 MiB RSS; `av130`: 176.25 s / 22.87 MB / 1.61 GiB combined RSS; `av160`: 407.04 s / 41.06 MB / 1.61 GiB combined RSS), 60-frame calibrations, and quality measurements are documented in [ROADMAP.md](docs/ROADMAP.md); they do not prove quality or speed for every video.

The implementation does not yet satisfy all the requested advanced algorithms or numerical performance targets. See [ROADMAP.md](docs/ROADMAP.md) for detailed status and remaining work. See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md) for contribution and vulnerability-reporting guidelines. The name has not been cleared for trademark, package or domain availability; patent and license risk requires independent legal review.

## Third-party assets and notices

- Studio embeds the MIT-licensed [ProggyForever](assets/fonts/README.md) font ([LICENSE-ProggyForever.txt](assets/fonts/LICENSE-ProggyForever.txt)) instead of `eframe`'s bundled default fonts.
- [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [assets/upstream-licenses/](assets/upstream-licenses/) preserve upstream notices for the 160 linked Linux `x86_64` GUI dependencies (see [M5-license-inventory.json](docs/verification/M5-license-inventory.json) and [M5-notice-sources.json](docs/verification/M5-notice-sources.json)). Windows and macOS dependency graphs have not yet been audited.

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
