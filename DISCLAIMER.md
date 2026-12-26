# Disclaimer

This document states the technical, operational, and legal boundaries of Cadvren `v0.1.1`.

## 1. As-Is Warranty Disclaimer

Cadvren is provided "AS IS", without warranty of any kind, express or implied, including without limitation warranties of merchantability, fitness for a particular purpose, title, or non-infringement. Cadvren is dual-licensed under `MIT OR Apache-2.0`; see [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE) for the complete license terms and limitation of liability.

## 2. Release Maturity and Platform Scope

Cadvren `v0.1.1` is an early alpha release. Automated CI is not configured; release verification was performed locally on Linux `x86_64` (AVX2, Rust `1.99.1`, FFmpeg `8.0.1` with SVT-AV1 `v2.3.0`).

Code paths for Windows (`SetThreadInformation` EcoQoS, `SetConsoleCtrlHandler`, drive-letter path handling) and macOS (`aarch64` NEON, `QOS_CLASS_UTILITY`) are present in the source tree, but they have not been compiled or runtime-verified on Windows or macOS hardware, and Windows/macOS transitive dependency licenses have not yet been audited into [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## 3. Algorithmic and Visual Boundaries

Cadvren performs deterministic mathematical signal processing only. It contains no neural networks, no AI/ML model weights, and no generative hallucination.

- **2x upscaling:** Subject to the Nyquist-Shannon sampling theorem, Cadvren cannot invent lost ground-truth high-frequency detail. It produces a center-aligned Catmull-Rom and structure-tensor edge-tangent estimate constrained by a 3x3 local anti-ringing clamp and an exact integer 2x2 box-average luminance/chroma projection back to each source sample.
- **2x frame interpolation:** Motion is estimated with a four-level integer Gaussian pyramid and inverse-compositional 8x8 patch flow with forward/backward occlusion checking and hard scene-cut holding (`--cut-threshold`, default `0.15`). Artifacts can still occur on extreme or non-rigid motion, transparency, motion blur, or sudden illumination changes. Broad real-world video evaluation remains open.

## 4. Resource Pacing and Subprocess Memory

`--preset` (`eco`, `balanced`, `turbo`) and `--max-cpu` apply best-effort cooperative duty-cycle pacing on Cadvren's tile workers and request lowered background OS scheduling priority (`nice`/`SCHED_BATCH`/`ionice` on Linux, utility QoS on macOS, EcoQoS on Windows).

They are not hard kernel CPU quotas, cgroup limits, or thermal governors. They do not throttle external `ffmpeg` subprocesses. During 4K AV1 export, external `ffmpeg`/`libsvtav1` allocates its own threads and memory independently (measured combined process-tree peak RSS of `1.61 GiB` over full 7,200-frame `mixed-v2` runs, compared with `36-54 MiB` for the Cadvren engine itself).

## 5. Lossless and Format Boundaries

- **CVR archives (`.cvr`):** Store exact decoded planar 8-bit YUV420 pixel samples (plus optional encoded audio packet chunks in v4 Matroska passthrough). They do not preserve the original input MP4/MKV compressed video bitstream, variable frame-rate timing, subtitles, secondary tracks, or container metadata.
- **Near-lossless CVR (`--near-lossless`):** Leaves the `LL` subband and unchanged source tiles untouched, applying dead-zone rounding (`delta in {8, 4, 2}`) only to `LH`/`HL`/`HH` detail subbands when tile `MSE <= 0.8` (`PSNR >= 49.10 dB`) and the candidate byte length is strictly smaller than lossless. Actual size reduction depends on content entropy.
- **Compressed exports (`.mp4`, `.mkv`, `.webm`):** Encoded through external FFmpeg AV1 (`libsvtav1` or fallback `libaom-av1`) and are lossy. Decoding a `.cvr` to `.y4m` preserves the archived pixel samples exactly (normalizing Y4M header aspect/colorspace tags to `A0:0`).
- **Disk usage:** Uncompressed Y4M and CVR archives for high-resolution clips can be large. Verify available disk space before long runs.

## 6. Legal, Trademark, and Patent Notice

Core signal-processing, optical-flow, wavelet, and entropy-coding algorithms are implemented clean-room from public-domain mathematical literature without rANS/ANS coders, internal H.264/HEVC encoder or decoder linkage, or GPL/AGPL linkage. External `ffmpeg` and `ffplay` binaries remain separate user-installed subprocesses governed by their own licenses.

The project name "Cadvren" has not been formally cleared for trademark, package registry, or domain availability. Nothing in this repository constitutes legal advice, and independent trademark, license, and patent clearance has not been performed by counsel.
