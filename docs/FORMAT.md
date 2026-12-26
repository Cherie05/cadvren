# Cadvren container

This is an experimental format; v1–v3 store video only, while v4 supports optional audio. All integers are unsigned little-endian. It stores decoded pixel samples and does not preserve original frame markers or arbitrary video metadata. Frame dimensions must be even, 8-bit planar YUV420. All versions use reflected IEEE CRC32 polynomial `0xEDB88320`, initial and final XOR `0xffffffff`. CRC32 detects common accidental corruption; it is not authentication.

## Version 4

Magic is `CADVRN04`. The length-prefixed Y4M header is followed by a 32-bit feature mask: bit 0 (`1`) requests guarded near-lossless encoding, bit 1 (`2`) indicates an encoded audio payload is present, bit 2 (`4`) enables the all-zero tile Rice shorthand (`k = 255` with empty payload; readers treat files without bit 2 using the legacy tile decoder), bit 3 (`8`) enables split `LL`/detail Rice coding (with separate `k_ll` and `k_det` parameters per tile; `k_det = 255` indicates all `LH`/`HL`/`HH` detail coefficients are zero), and all other bits (`!15`) are invalid. Frame records and keyframe prediction follow v3. The frame CRC always covers the reconstructed samples. Lossless remains the default.

After the zero frame-length terminator, there is one audio block: eight-byte marker `CVRAUD04`, 64-bit payload length, 32-bit CRC32 of that payload, then that many bytes of an audio-only Matroska container. An absent audio track has zero length and zero CRC. Audio is copied in bounded 64 KiB chunks; the reader validates its length against the index and checks CRC even when exporting video-only Y4M. The audio payload retains encoded packets from the original stream through FFmpeg stream copy.

The v4 index is `CVRIDX04`, 64-bit frame count, 64-bit keyframe count, `(frame number, absolute frame offset)` pairs, and one 64-bit absolute audio-block offset. The final footer is the 64-bit absolute index offset and `CVREND04`. Thus index plus footer occupies `48 + 16 * keyframe_count` bytes. The audio block occupies exactly the region between the frame terminator and the index. Frames, features, marker flags and index boundaries are validated before decoding.

Optional near-lossless coding leaves the `LL` subband untouched and applies dead-zone rounding toward zero (`delta ∈ {8, 4, 2}`) only to detail subbands (`LH`, `HL`, `HH`) on active tiles. Unchanged source tiles emit `k_ll = 255` immediately and retain the previous reconstructed samples, preventing temporal noise accumulation. For each active tile, the encoder inverse-transforms the candidate and accepts the strongest step where all reconstructed samples lie in `0–255`, tile SSE satisfies `5 * SSE <= 4 * sample_count` (`MSE <= 0.8`, `PSNR >= 49.10 dB`), and the encoded tile is strictly smaller than lossless. Rejected tiles and incompressible frames retain exact samples. Prediction always uses the previously reconstructed frame, preventing temporal drift outside the per-frame bound. The decoder uses the same reversible transform as lossless; no special quantization inverse is applied. Compression ratio depends on content; `MSE <= 0.8` does not guarantee a fixed percentage reduction on high-entropy moving textures.

Decoding to MKV/MP4/WebM can restore the audio through FFmpeg stream copy. `--no-audio` discards it. Y4M output is video-only. A nonzero `--start-frame` seeks the audio input to the corresponding nominal video time; packet-copy excerpt boundaries can be limited by the audio codec's packet precision. V1/v2/v3 archives remain readable.

## Version 3

1. Eight-byte magic `CADVRN03`.
2. A 32-bit byte length and that many UTF-8 Y4M header bytes (maximum 4096).
3. Zero or more frame records: 32-bit payload length, 32-bit CRC32 of reconstructed pixel bytes, one-byte flags, and payload. A zero length ends the frame sequence and has no CRC, flags, or payload. Payloads are bounded by the raw frame size.
4. The index starts immediately after the terminating zero length: eight-byte marker `CVRIDX03`, 64-bit total frame count, 64-bit keyframe count, and for each keyframe a 64-bit zero-based frame number followed by its 64-bit absolute file offset. The final 16 bytes are the 64-bit absolute index offset and eight-byte marker `CVREND03`.

Flags bit 0 selects coding type: 0 is a raw Y, U, V frame of `width × height × 3 / 2` bytes; 1 uses the tile coding described below. Bit 1 marks a keyframe; all other bits must be zero. Every 30th frame, beginning with frame 0, is a keyframe predicted from zero. The index lists exactly those keyframes. Other frames predict from the previous reconstructed frame. Decoding from a requested frame starts at its preceding keyframe and reconstructs at most 29 earlier frames.

### Tile coding

For type 1, iterate Y, U and V planes, and for each plane iterate 64×64 tiles in raster order (edge tiles can be smaller). Each tile record has a 32-bit byte length, an 8-bit Rice parameter `k` (0–12, or `255` when CVR v4 feature bit 2 is set), and the bitstream. When `k = 255` and feature bit 2 is enabled, the byte length must be `0`, the payload is empty, and all tile residuals are zero (copying directly from the predictor).

When CVR v4 feature bit 3 (`8`) is set (split subband Rice coding), the byte `k` is `k_ll` for the top-left `ceil(tw/2) × ceil(th/2)` `LL` subband, and (when `k_ll != 255`) the payload begins with one byte `k_det` (`0–12`, or `255` when all `LH`/`HL`/`HH` detail coefficients are zero), followed by the `LL` Rice stream (row-major) and, if `k_det != 255`, the remaining detail coefficients (row-major) in the same bit stream padded with zero bits to the final byte.

Subtract the previous frame samples (or zero for a keyframe), then perform one reversible CDF 5/3 lifting level along each row and then each column, using replicated even edge samples. Coefficients are stored in the transform's row-major order, mapped to unsigned using zigzag (`2x` for nonnegative, `-2x-1` for negative). Each value is Rice coded as `q` zero bits then one bit, followed by the `k` low bits, most-significant bit first. The last byte is padded with zero bits. The decoder reverses column then row transforms, adds the predictor, and validates sample range and CRC. An encoder stores a raw frame when the coded payload is not smaller.

## Version 2

Magic is `CADVRN02`. Header and frame records are the same as v3 except the one-byte field contains only coding type 0 or 1. The first frame predicts from zero, and every later frame predicts from the preceding reconstructed frame. There is no keyframe flag, index, or footer; the zero length terminates the file. Version 2 remains readable, and seeking uses sequential decoding.

## Version 1

Magic is `CADVRN01`. The header is the same as v3. Frame records are 32-bit raw frame length, 32-bit CRC32, and raw Y/U/V bytes; there is no coding type byte. A zero 32-bit length terminates the stream. Version 1 remains readable, and seeking uses sequential decoding.
