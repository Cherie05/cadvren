//! Reversible tile transform and adaptive Rice coding for Cadvren CVR archives (v2–v4).
use crate::{
    tiles::{Output, TilePool},
    Result, Video,
};
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    Mutex,
};

const TILE: usize = 64;

// JPEG-2000-style reversible 5/3 lifting; arithmetic right shifts provide floor division.
fn forward_line(line: &mut [i32], tmp: &mut [i32]) {
    let n = line.len();
    if n < 2 {
        return;
    }
    let low = n.div_ceil(2);
    let (l, h) = tmp[..n].split_at_mut(low);
    crate::simd::lifting_predict(line, h, false, false);
    crate::simd::lifting_update(line, h, l, false, false);
    line.copy_from_slice(&tmp[..n]);
}
fn inverse_line(line: &mut [i32], tmp: &mut [i32]) {
    let n = line.len();
    if n < 2 {
        return;
    }
    let low = n.div_ceil(2);
    let mut even = [0i32; TILE];
    let mut odd = [0i32; TILE];
    odd[..n / 2].copy_from_slice(&line[low..]);
    crate::simd::lifting_update(&line[..low], &line[low..], &mut even[..low], true, false);
    crate::simd::lifting_predict(&even[..low], &mut odd[..n / 2], true, false);
    for i in 0..low {
        tmp[2 * i] = even[i];
    }
    for i in 0..n / 2 {
        tmp[2 * i + 1] = odd[i];
    }
    line.copy_from_slice(&tmp[..n]);
}
fn transform(tile: &mut [i32], width: usize, height: usize, inverse: bool) {
    let mut line = [0i32; TILE];
    let mut temp = [0i32; TILE];
    if !inverse {
        for row in tile.chunks_exact_mut(width) {
            forward_line(row, &mut temp);
        }
        for x in 0..width {
            for y in 0..height {
                line[y] = tile[y * width + x];
            }
            forward_line(&mut line[..height], &mut temp);
            for y in 0..height {
                tile[y * width + x] = line[y];
            }
        }
    } else {
        for x in 0..width {
            for y in 0..height {
                line[y] = tile[y * width + x];
            }
            inverse_line(&mut line[..height], &mut temp);
            for y in 0..height {
                tile[y * width + x] = line[y];
            }
        }
        for row in tile.chunks_exact_mut(width) {
            inverse_line(row, &mut temp);
        }
    }
}
struct BitsOut<'a> {
    bytes: &'a mut Vec<u8>,
    acc: u64,
    used: u32,
}
impl<'a> BitsOut<'a> {
    fn new(bytes: &'a mut Vec<u8>) -> Self {
        bytes.clear();
        Self {
            bytes,
            acc: 0,
            used: 0,
        }
    }
    #[inline]
    fn flush_full(&mut self) {
        while self.used >= 8 {
            self.used -= 8;
            self.bytes.push((self.acc >> self.used) as u8);
            self.acc &= (1u64 << self.used) - 1;
        }
    }
    #[inline]
    fn write_zeros(&mut self, mut count: u32) {
        if count == 0 {
            return;
        }
        let fill = 8 - (self.used & 7);
        if self.used & 7 != 0 && count >= fill {
            self.acc <<= fill;
            self.used += fill;
            count -= fill;
            self.flush_full();
        }
        if count >= 8 {
            let full_bytes = (count / 8) as usize;
            self.bytes.resize(self.bytes.len() + full_bytes, 0);
            count &= 7;
        }
        if count > 0 {
            self.acc <<= count;
            self.used += count;
            self.flush_full();
        }
    }
    #[inline]
    fn write_bits(&mut self, value: u32, count: u32) {
        debug_assert!(count <= 32);
        let mask = if count == 32 {
            u64::MAX
        } else {
            (1u64 << count) - 1
        };
        self.acc = (self.acc << count) | (value as u64 & mask);
        self.used += count;
        self.flush_full();
    }
    #[inline]
    fn finish(mut self) {
        self.flush_full();
        if self.used != 0 {
            self.bytes.push((self.acc << (8 - self.used)) as u8);
        }
    }
}
struct BitsIn<'a> {
    bytes: &'a [u8],
    byte_pos: usize,
    buf: u64,
    avail: u32,
    pos: usize,
}
impl<'a> BitsIn<'a> {
    #[inline]
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            byte_pos: 0,
            buf: 0,
            avail: 0,
            pos: 0,
        }
    }
    #[inline]
    fn refill(&mut self) {
        if self.avail == 0 && self.byte_pos + 8 <= self.bytes.len() {
            let mut chunk = [0u8; 8];
            chunk.copy_from_slice(&self.bytes[self.byte_pos..self.byte_pos + 8]);
            self.buf = u64::from_be_bytes(chunk);
            self.byte_pos += 8;
            self.avail = 64;
            return;
        }
        while self.avail <= 56 && self.byte_pos < self.bytes.len() {
            self.buf |= (self.bytes[self.byte_pos] as u64) << (56 - self.avail);
            self.byte_pos += 1;
            self.avail += 8;
        }
    }
    #[inline]
    fn read_rice(&mut self, k: u8) -> std::result::Result<i32, &'static str> {
        let mut q = 0u32;
        loop {
            if self.avail < 32 {
                self.refill();
            }
            if self.avail == 0 {
                return Err("truncated Rice data");
            }
            let lz = self.buf.leading_zeros();
            if lz < self.avail {
                q = q.checked_add(lz).ok_or("Rice code exceeds bound")?;
                if q > 16384 {
                    return Err("Rice code exceeds bound");
                }
                let consume = lz + 1;
                if consume == 64 {
                    self.buf = 0;
                } else {
                    self.buf <<= consume;
                }
                self.avail -= consume;
                self.pos += consume as usize;
                break;
            }
            q = q.checked_add(self.avail).ok_or("Rice code exceeds bound")?;
            if q > 16384 {
                return Err("Rice code exceeds bound");
            }
            self.pos += self.avail as usize;
            self.buf = 0;
            self.avail = 0;
        }
        let mut u = q << k;
        if k > 0 {
            let k_bits = k as u32;
            if self.avail < k_bits {
                self.refill();
            }
            if self.avail < k_bits {
                return Err("truncated Rice data");
            }
            u |= (self.buf >> (64 - k_bits)) as u32;
            self.buf <<= k_bits;
            self.avail -= k_bits;
            self.pos += k_bits as usize;
        }
        if u > 16384 {
            return Err("wavelet coefficient exceeds bound");
        }
        Ok(((u >> 1) as i32) ^ -((u & 1) as i32))
    }
    #[inline]
    fn finish(&mut self) -> std::result::Result<(), &'static str> {
        // Padding must be zero, and the record must contain no unused bytes.
        if self.bytes.len() != self.pos.div_ceil(8) {
            return Err("extra Rice data");
        }
        let rem = self.bytes.len() * 8 - self.pos;
        if rem > 0 {
            if (self.avail as usize) < rem {
                self.refill();
            }
            if self.buf >> (64 - rem) != 0 {
                return Err("invalid Rice padding");
            }
        }
        Ok(())
    }
}
fn encode_tile(tile: &[i32], encoded: &mut Vec<u8>) -> u8 {
    encoded.clear();
    if tile.iter().all(|&v| v == 0) {
        return 255;
    }
    let sum: u64 = tile.iter().map(|&x| ((x << 1) ^ (x >> 31)) as u64).sum();
    let mean = sum / tile.len() as u64;
    let k = if mean == 0 {
        0
    } else {
        (63 - mean.leading_zeros()).min(12) as u8
    };
    let mut out = BitsOut::new(encoded);
    let k_bits = k as u32;
    let k_mask = (1u32 << k_bits) - 1;
    for &v in tile {
        let u = ((v << 1) ^ (v >> 31)) as u32;
        out.write_zeros(u >> k_bits);
        out.write_bits((1u32 << k_bits) | (u & k_mask), k_bits + 1);
    }
    out.finish();
    k
}
fn k_from_mean(mean: u64) -> u8 {
    if mean == 0 {
        0
    } else {
        (63 - mean.leading_zeros()).min(12) as u8
    }
}
fn encode_tile_split(tile: &[i32], tw: usize, th: usize, encoded: &mut Vec<u8>) -> u8 {
    encoded.clear();
    if tile.iter().all(|&v| v == 0) {
        return 255;
    }
    let lw = tw.div_ceil(2);
    let lh = th.div_ceil(2);
    let (mut ll_sum, mut det_sum, mut ll_cnt, mut det_cnt) = (0u64, 0u64, 0u64, 0u64);
    let mut det_nonzero = false;
    for yy in 0..th {
        let row = &tile[yy * tw..(yy + 1) * tw];
        for (xx, &v) in row.iter().enumerate() {
            let u = ((v << 1) ^ (v >> 31)) as u32 as u64;
            if xx < lw && yy < lh {
                ll_sum += u;
                ll_cnt += 1;
            } else {
                det_sum += u;
                det_cnt += 1;
                det_nonzero |= v != 0;
            }
        }
    }
    let k_ll = k_from_mean(ll_sum / ll_cnt.max(1));
    let k_det = if !det_nonzero {
        255
    } else {
        k_from_mean(det_sum / det_cnt.max(1))
    };
    let mut out = BitsOut::new(encoded);
    out.bytes.push(k_det);
    let k_ll_bits = k_ll as u32;
    let k_ll_mask = (1u32 << k_ll_bits) - 1;
    for yy in 0..lh {
        let row = &tile[yy * tw..yy * tw + lw];
        for &v in row {
            let u = ((v << 1) ^ (v >> 31)) as u32;
            out.write_zeros(u >> k_ll_bits);
            out.write_bits((1u32 << k_ll_bits) | (u & k_ll_mask), k_ll_bits + 1);
        }
    }
    if k_det != 255 {
        let k_det_bits = k_det as u32;
        let k_det_mask = (1u32 << k_det_bits) - 1;
        for yy in 0..th {
            let start_x = if yy < lh { lw } else { 0 };
            for &v in &tile[yy * tw + start_x..(yy + 1) * tw] {
                let u = ((v << 1) ^ (v >> 31)) as u32;
                out.write_zeros(u >> k_det_bits);
                out.write_bits((1u32 << k_det_bits) | (u & k_det_mask), k_det_bits + 1);
            }
        }
    }
    out.finish();
    k_ll
}
fn decode_tile_split_fast(
    data: &[u8],
    k_ll: u8,
    tw: usize,
    th: usize,
    tile: &mut [i32],
) -> std::result::Result<(), &'static str> {
    if k_ll == 255 && data.is_empty() {
        tile.fill(0);
        return Ok(());
    }
    if k_ll > 12 {
        return Err("invalid Rice parameter");
    }
    let &k_det = data.first().ok_or("truncated split tile header")?;
    if k_det > 12 && k_det != 255 {
        return Err("invalid detail Rice parameter");
    }
    let mut input = BitsIn::new(&data[1..]);
    let lw = tw.div_ceil(2);
    let lh = th.div_ceil(2);
    for yy in 0..lh {
        for xx in 0..lw {
            tile[yy * tw + xx] = input.read_rice(k_ll)?;
        }
    }
    if k_det == 255 {
        for yy in 0..th {
            let start_x = if yy < lh { lw } else { 0 };
            tile[yy * tw + start_x..(yy + 1) * tw].fill(0);
        }
    } else {
        for yy in 0..th {
            let start_x = if yy < lh { lw } else { 0 };
            for xx in start_x..tw {
                tile[yy * tw + xx] = input.read_rice(k_det)?;
            }
        }
    }
    input.finish()
}
#[cfg(test)]
fn decode_tile_split(data: &[u8], k_ll: u8, tw: usize, th: usize, tile: &mut [i32]) -> Result<()> {
    decode_tile_split_fast(data, k_ll, tw, th, tile).map_err(Into::into)
}
fn decode_tile_fast(
    data: &[u8],
    k: u8,
    tile: &mut [i32],
    allow_zero: bool,
) -> std::result::Result<(), &'static str> {
    if k == 255 && allow_zero && data.is_empty() {
        tile.fill(0);
        return Ok(());
    }
    if k > 12 {
        return Err("invalid Rice parameter");
    }
    let mut input = BitsIn::new(data);
    for value in tile.iter_mut() {
        *value = input.read_rice(k)?;
    }
    input.finish()
}
#[cfg(test)]
fn decode_tile(data: &[u8], k: u8, tile: &mut [i32], allow_zero: bool) -> Result<()> {
    decode_tile_fast(data, k, tile, allow_zero).map_err(Into::into)
}
fn planes(v: &Video) -> [(usize, usize, usize); 3] {
    let y = v.width * v.height;
    [
        (0, v.width, v.height),
        (y, v.width / 2, v.height / 2),
        (y + y / 4, v.width / 2, v.height / 2),
    ]
}
/// None means raw storage is smaller. Prediction uses the previous reconstructed frame.
pub fn compress(frame: &[u8], prev: &[u8], video: &Video) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(frame.len() / 2);
    let mut tile = [0i32; TILE * TILE];
    let mut encoded = Vec::with_capacity(TILE * TILE);
    for (offset, width, height) in planes(video) {
        for y in (0..height).step_by(TILE) {
            for x in (0..width).step_by(TILE) {
                let tw = TILE.min(width - x);
                let th = TILE.min(height - y);
                let mut nonzero = false;
                for yy in 0..th {
                    let row_start = offset + (y + yy) * width + x;
                    let dst = &mut tile[yy * tw..(yy + 1) * tw];
                    let frow = &frame[row_start..row_start + tw];
                    let prow = &prev[row_start..row_start + tw];
                    for xx in 0..tw {
                        let d = frow[xx] as i32 - prow[xx] as i32;
                        nonzero |= d != 0;
                        dst[xx] = d;
                    }
                }
                let k = if !nonzero {
                    encoded.clear();
                    255
                } else {
                    let values = &mut tile[..tw * th];
                    transform(values, tw, th, false);
                    encode_tile(values, &mut encoded)
                };
                if out.len() + 5 + encoded.len() >= frame.len() {
                    return None;
                }
                out.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
                out.push(k);
                out.extend_from_slice(&encoded);
            }
        }
    }
    Some(out)
}
#[cfg(test)]
pub fn decompress(data: &[u8], prev: &[u8], frame: &mut [u8], video: &Video) -> Result<()> {
    decompress_mode(data, prev, frame, video, true, false)
}
#[cfg(test)]
fn decompress_mode(
    data: &[u8],
    prev: &[u8],
    frame: &mut [u8],
    video: &Video,
    allow_zero: bool,
    split: bool,
) -> Result<()> {
    let mut pos = 0usize;
    let mut tile = [0i32; TILE * TILE];
    for (offset, width, height) in planes(video) {
        for y in (0..height).step_by(TILE) {
            for x in (0..width).step_by(TILE) {
                let tw = TILE.min(width - x);
                let th = TILE.min(height - y);
                let header = data.get(pos..pos + 5).ok_or("truncated tile header")?;
                let len = u32::from_le_bytes(header[..4].try_into()?) as usize;
                let k = header[4];
                pos += 5;
                let end = pos.checked_add(len).ok_or("tile length overflow")?;
                let bits = data.get(pos..end).ok_or("truncated tile")?;
                pos = end;
                if k == 255 && allow_zero && bits.is_empty() {
                    for yy in 0..th {
                        let start = offset + (y + yy) * width + x;
                        frame[start..start + tw].copy_from_slice(&prev[start..start + tw]);
                    }
                    continue;
                }
                let values = &mut tile[..tw * th];
                if split {
                    decode_tile_split_fast(bits, k, tw, th, values)?;
                } else {
                    decode_tile_fast(bits, k, values, allow_zero)?;
                }
                transform(values, tw, th, true);
                for yy in 0..th {
                    for xx in 0..tw {
                        let i = offset + (y + yy) * width + x + xx;
                        let value = prev[i] as i32 + values[yy * tw + xx];
                        if !(0..=255).contains(&value) {
                            return Err("invalid reconstructed sample".into());
                        }
                        frame[i] = value as u8;
                    }
                }
            }
        }
    }
    if pos != data.len() {
        return Err("extra data after tiles".into());
    }
    Ok(())
}

/// Reusable parallel CVR v2-v4 tile decoder (zero per-frame heap churn after warm-up).
#[derive(Clone, Copy)]
struct TileSpan {
    start: usize,
    end: usize,
    k: u8,
}
pub struct Decoder {
    metas: Vec<TileMeta>,
    spans: Vec<TileSpan>,
    failed: AtomicBool,
    error: Mutex<Option<&'static str>>,
}
impl Decoder {
    pub fn new(video: &Video) -> Self {
        let mut metas = Vec::new();
        for (plane, (offset, width, height)) in planes(video).into_iter().enumerate() {
            for y in (0..height).step_by(TILE) {
                for x in (0..width).step_by(TILE) {
                    metas.push(TileMeta {
                        plane,
                        offset,
                        width,
                        x,
                        y,
                        tw: TILE.min(width - x),
                        th: TILE.min(height - y),
                    });
                }
            }
        }
        let count = metas.len();
        Self {
            metas,
            spans: Vec::with_capacity(count),
            failed: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    }
    pub fn decode(
        &mut self,
        data: &[u8],
        prev: &[u8],
        frame: &mut [u8],
        allow_zero: bool,
        split: bool,
        pool: &mut TilePool,
    ) -> Result<()> {
        // Index tile spans sequentially (5-byte headers, zero wire-format change) so workers decode in parallel.
        self.spans.clear();
        let mut pos = 0usize;
        for _ in 0..self.metas.len() {
            let header = data.get(pos..pos + 5).ok_or("truncated tile header")?;
            let len = u32::from_le_bytes(header[..4].try_into()?) as usize;
            let k = header[4];
            pos += 5;
            let end = pos.checked_add(len).ok_or("tile length overflow")?;
            if end > data.len() {
                return Err("truncated tile".into());
            }
            self.spans.push(TileSpan { start: pos, end, k });
            pos = end;
        }
        if pos != data.len() {
            return Err("extra data after tiles".into());
        }
        self.failed.store(false, Ordering::Relaxed);
        *self.error.lock().unwrap() = None;
        struct Job<'a> {
            metas: &'a [TileMeta],
            spans: &'a [TileSpan],
            data: &'a [u8],
            prev: &'a [u8],
            out: Output<'a>,
            allow_zero: bool,
            split: bool,
            failed: &'a AtomicBool,
            error: &'a Mutex<Option<&'static str>>,
        }
        fn record_err(j: &Job<'_>, msg: &'static str) {
            let mut slot = j.error.lock().unwrap();
            if slot.is_none() {
                *slot = Some(msg);
            }
            j.failed.store(true, Ordering::Relaxed);
        }
        fn worker(j: &Job<'_>, index: usize) -> u64 {
            if j.failed.load(Ordering::Relaxed) {
                return 0;
            }
            let meta = &j.metas[index];
            let span = j.spans[index];
            let bits = &j.data[span.start..span.end];
            let (tw, th, w, off) = (meta.tw, meta.th, meta.width, meta.offset);
            if span.k == 255 && j.allow_zero && bits.is_empty() {
                for yy in 0..th {
                    let start = off + (meta.y + yy) * w + meta.x;
                    // SAFETY: disjoint tile rectangle owned exclusively by this worker.
                    unsafe {
                        j.out.copy(start, &j.prev[start..start + tw]);
                    }
                }
                return 1;
            }
            let mut tile = [0i32; TILE * TILE];
            let values = &mut tile[..tw * th];
            let res = if j.split {
                decode_tile_split_fast(bits, span.k, tw, th, values)
            } else {
                decode_tile_fast(bits, span.k, values, j.allow_zero)
            };
            if let Err(msg) = res {
                record_err(j, msg);
                return 0;
            }
            transform(values, tw, th, true);
            let mut row = [0u8; TILE];
            for yy in 0..th {
                let start = off + (meta.y + yy) * w + meta.x;
                for xx in 0..tw {
                    let value = j.prev[start + xx] as i32 + values[yy * tw + xx];
                    if !(0..=255).contains(&value) {
                        record_err(j, "invalid reconstructed sample");
                        return 0;
                    }
                    row[xx] = value as u8;
                }
                // SAFETY: disjoint tile rectangle owned exclusively by this worker.
                unsafe {
                    j.out.copy(start, &row[..tw]);
                }
            }
            0
        }
        let job = Job {
            metas: &self.metas,
            spans: &self.spans,
            data,
            prev,
            out: Output::new(frame),
            allow_zero,
            split,
            failed: &self.failed,
            error: &self.error,
        };
        pool.run(&job, self.metas.len(), worker)?;
        if self.failed.load(Ordering::Relaxed) {
            return Err(self
                .error
                .lock()
                .unwrap()
                .take()
                .unwrap_or("tile decode failed")
                .into());
        }
        Ok(())
    }
}
/// Reusable parallel CVR v4 split-subband encoder (zero per-frame heap churn after warm-up).
struct TileResult {
    k: u8,
    bytes: Vec<u8>,
    scratch: Vec<u8>,
}
struct TileMeta {
    plane: usize,
    offset: usize,
    width: usize,
    x: usize,
    y: usize,
    tw: usize,
    th: usize,
}
pub struct Encoder {
    metas: Vec<TileMeta>,
    slots: Vec<Mutex<TileResult>>,
    pub out: Vec<u8>,
    scale_cols: [usize; 3],
    scale_offsets: [usize; 3],
}
impl Encoder {
    pub fn new(video: &Video) -> Self {
        let mut metas = Vec::new();
        for (plane, (offset, width, height)) in planes(video).into_iter().enumerate() {
            for y in (0..height).step_by(TILE) {
                for x in (0..width).step_by(TILE) {
                    metas.push(TileMeta {
                        plane,
                        offset,
                        width,
                        x,
                        y,
                        tw: TILE.min(width - x),
                        th: TILE.min(height - y),
                    });
                }
            }
        }
        let slots = (0..metas.len())
            .map(|_| {
                Mutex::new(TileResult {
                    k: 255,
                    bytes: Vec::with_capacity(512),
                    scratch: Vec::new(),
                })
            })
            .collect();
        let sw = video.width / 2;
        let sh = video.height / 2;
        let sc0 = sw.div_ceil(TILE);
        let sc1 = (sw / 2).div_ceil(TILE);
        let n0 = sc0 * sh.div_ceil(TILE);
        let n1 = sc1 * (sh / 2).div_ceil(TILE);
        let frame_bytes = video.width * video.height * 3 / 2;
        Self {
            metas,
            slots,
            out: Vec::with_capacity(frame_bytes),
            scale_cols: [sc0, sc1, sc1],
            scale_offsets: [0, n0, n0 + n1],
        }
    }
    fn tile_is_static(&self, meta: &TileMeta, mask: Option<&[AtomicU8]>) -> bool {
        let Some(mask) = mask else {
            return false;
        };
        // Each 64x64 source tile covers a 128x128 (2x2) block of output tiles.
        let sx = meta.x / (TILE * 2);
        let sy = meta.y / (TILE * 2);
        let idx = self.scale_offsets[meta.plane] + sy * self.scale_cols[meta.plane] + sx;
        mask.get(idx)
            .is_some_and(|f| f.load(Ordering::Relaxed) != 0)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        frame: &[u8],
        prev: &[u8],
        prev_src: Option<&[u8]>,
        static_mask: Option<&[AtomicU8]>,
        near: bool,
        reconstructed: Option<&mut [u8]>,
        pool: &mut TilePool,
    ) -> Result<bool> {
        struct Job<'a> {
            enc: &'a Encoder,
            frame: &'a [u8],
            prev: &'a [u8],
            prev_src: Option<&'a [u8]>,
            static_mask: Option<&'a [AtomicU8]>,
            near: bool,
            recon: Option<Output<'a>>,
        }
        fn worker(j: &Job<'_>, index: usize) -> u64 {
            let meta = &j.enc.metas[index];
            let (tw, th, w, off) = (meta.tw, meta.th, meta.width, meta.offset);
            let n = tw * th;
            let mut slot = j.enc.slots[index].lock().unwrap();
            let mut skipped = 0u64;
            // Fast path: static mask guarantees source tile is unchanged from previous source frame.
            let source_static = j.enc.tile_is_static(meta, j.static_mask)
                || j.prev_src.is_some_and(|ps| {
                    (0..th).all(|yy| {
                        let start = off + (meta.y + yy) * w + meta.x;
                        crate::simd::differences(
                            &j.frame[start..start + tw],
                            &ps[start..start + tw],
                        ) == (0, 0)
                    })
                });
            if source_static {
                if let Some(recon) = &j.recon {
                    for yy in 0..th {
                        let start = off + (meta.y + yy) * w + meta.x;
                        // SAFETY: disjoint tile rectangle owned exclusively by this worker.
                        unsafe {
                            recon.copy(start, &j.prev[start..start + tw]);
                        }
                    }
                }
                slot.k = 255;
                slot.bytes.clear();
                return 1;
            }
            let mut tile = [0i32; TILE * TILE];
            let mut nonzero = false;
            for yy in 0..th {
                let start = off + (meta.y + yy) * w + meta.x;
                let dst = &mut tile[yy * tw..(yy + 1) * tw];
                let frow = &j.frame[start..start + tw];
                let prow = &j.prev[start..start + tw];
                for xx in 0..tw {
                    let d = frow[xx] as i32 - prow[xx] as i32;
                    nonzero |= d != 0;
                    dst[xx] = d;
                }
            }
            if !nonzero {
                if let Some(recon) = &j.recon {
                    for yy in 0..th {
                        let start = off + (meta.y + yy) * w + meta.x;
                        // SAFETY: disjoint tile rectangle owned exclusively by this worker.
                        unsafe {
                            recon.copy(start, &j.frame[start..start + tw]);
                        }
                    }
                }
                slot.k = 255;
                slot.bytes.clear();
                skipped = 1;
                return skipped;
            }
            transform(&mut tile[..n], tw, th, false);
            if !j.near {
                slot.k = encode_tile_split(&tile[..n], tw, th, &mut slot.bytes);
                return skipped;
            }
            // Near-lossless: quantize detail subbands (LH/HL/HH) ONLY, never LL.
            // Pick the strongest dead-zone step that satisfies MSE <= 0.8 (PSNR >= 49.10 dB)
            // and never exceeds lossless byte count.
            let mut original = [0i32; TILE * TILE];
            original[..n].copy_from_slice(&tile[..n]);
            let slot_ref = &mut *slot;
            let mut best_k = encode_tile_split(&original[..n], tw, th, &mut slot_ref.bytes);
            let lw = tw.div_ceil(2);
            let lh = th.div_ceil(2);
            let mut inverse = [0i32; TILE * TILE];
            let mut candidate = [0i32; TILE * TILE];
            let mut accepted = false;
            let mut accepted_recon = [0i32; TILE * TILE];
            // Only try delta=8 if the tile fits; fall back to 4 and 2.
            for delta in [8i32, 4, 2] {
                candidate[..n].copy_from_slice(&original[..n]);
                let mut changed = false;
                let mut approx_sse = 0u64;
                for yy in 0..th {
                    let start_x = if yy < lh { lw } else { 0 };
                    for xx in start_x..tw {
                        let v = &mut candidate[yy * tw + xx];
                        let q = (*v / delta) * delta;
                        let diff = *v - q;
                        changed |= diff != 0;
                        approx_sse += (diff * diff) as u64;
                        *v = q;
                    }
                }
                // Skip inverse transform when coefficient quantization energy alone exceeds ~3x the MSE budget.
                if !changed || approx_sse > n as u64 * 3 {
                    continue;
                }
                inverse[..n].copy_from_slice(&candidate[..n]);
                transform(&mut inverse[..n], tw, th, true);
                let mut sse = 0u64;
                let mut valid = true;
                for yy in 0..th {
                    let start = off + (meta.y + yy) * w + meta.x;
                    for xx in 0..tw {
                        let i = start + xx;
                        let value = j.prev[i] as i32 + inverse[yy * tw + xx];
                        valid &= (0..=255).contains(&value);
                        let d = value - j.frame[i] as i32;
                        sse += (d * d) as u64;
                    }
                }
                if valid && sse * 5 <= n as u64 * 4 {
                    let cand_k = encode_tile_split(&candidate[..n], tw, th, &mut slot_ref.scratch);
                    if slot_ref.scratch.len() < slot_ref.bytes.len() {
                        best_k = cand_k;
                        std::mem::swap(&mut slot_ref.bytes, &mut slot_ref.scratch);
                        accepted_recon[..n].copy_from_slice(&inverse[..n]);
                        accepted = true;
                        break;
                    }
                }
            }
            if let Some(recon) = &j.recon {
                let mut row = [0u8; TILE];
                for yy in 0..th {
                    let start = off + (meta.y + yy) * w + meta.x;
                    if accepted {
                        for xx in 0..tw {
                            row[xx] =
                                (j.prev[start + xx] as i32 + accepted_recon[yy * tw + xx]) as u8;
                        }
                        // SAFETY: disjoint tile rectangle owned exclusively by this worker.
                        unsafe {
                            recon.copy(start, &row[..tw]);
                        }
                    } else {
                        // SAFETY: disjoint tile rectangle owned exclusively by this worker.
                        unsafe {
                            recon.copy(start, &j.frame[start..start + tw]);
                        }
                    }
                }
            }
            slot_ref.k = best_k;
            skipped
        }
        let job = Job {
            enc: self,
            frame,
            prev,
            prev_src,
            static_mask,
            near,
            recon: reconstructed.map(Output::new),
        };
        pool.run(&job, self.metas.len(), worker)?;
        self.out.clear();
        for slot in &self.slots {
            let slot = slot.lock().unwrap();
            if self.out.len() + 5 + slot.bytes.len() >= frame.len() {
                return Ok(false);
            }
            self.out
                .extend_from_slice(&(slot.bytes.len() as u32).to_le_bytes());
            self.out.push(slot.k);
            self.out.extend_from_slice(&slot.bytes);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lifting_round_trip_varied_sizes() {
        for n in 1..=64 {
            let original: Vec<i32> = (0..n).map(|i| (i * 173 % 511) - 255).collect();
            let mut data = original.clone();
            let mut temp = [0; 64];
            forward_line(&mut data, &mut temp);
            inverse_line(&mut data, &mut temp);
            assert_eq!(data, original, "length {n}");
        }
    }
    #[test]
    fn tile_codec_round_trip() {
        let v = Video {
            width: 130,
            height: 70,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".to_string(),
        };
        let n = v.size().unwrap();
        let prev = vec![64; n];
        let mut frame = prev.clone();
        for i in (0..n).step_by(73) {
            frame[i] = 128;
        }
        let bytes = compress(&frame, &prev, &v).unwrap();
        let mut out = vec![0; n];
        decompress(&bytes, &prev, &mut out, &v).unwrap();
        assert_eq!(out, frame);
    }
    #[test]
    fn rice_bit_buffer_matches_reference_and_fuzz_rejects_safely() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut encoded = Vec::new();
        for len in [1, 7, 16, 64, 257] {
            let values: Vec<i32> = (0..len)
                .map(|i| {
                    if i % 11 == 0 {
                        0
                    } else {
                        ((next() % 1021) as i32) - 510
                    }
                })
                .collect();
            let k = encode_tile(&values, &mut encoded);
            let mut decoded = vec![0i32; len];
            decode_tile(&encoded, k, &mut decoded, true).unwrap();
            assert_eq!(decoded, values);
            if k == 255 {
                assert!(encoded.is_empty());
                continue;
            }
            // Reference bit-by-bit check to lock down format compatibility.
            let mut expected = Vec::new();
            let (mut byte, mut used) = (0u8, 0u8);
            let mut push = |b: u8| {
                byte |= b << (7 - used);
                used += 1;
                if used == 8 {
                    expected.push(byte);
                    byte = 0;
                    used = 0;
                }
            };
            for &v in &values {
                let u = ((v << 1) ^ (v >> 31)) as u32;
                for _ in 0..(u >> k) {
                    push(0);
                }
                push(1);
                for bit in (0..k).rev() {
                    push(((u >> bit) & 1) as u8);
                }
            }
            if used != 0 {
                expected.push(byte);
            }
            assert_eq!(encoded, expected);
        }
        // Fuzz decode_tile with random lengths, k parameters, and payloads.
        let mut tile = vec![0i32; 64];
        let mut buf = Vec::with_capacity(128);
        for _ in 0..2000 {
            let n = (next() % 96) as usize;
            buf.clear();
            for _ in 0..n {
                buf.push(next() as u8);
            }
            let k = match next() % 6 {
                0 => 255,
                1 => (next() % 20) as u8,
                _ => (next() % 13) as u8,
            };
            let _ = decode_tile(&buf, k, &mut tile, (next() & 1) == 0);
        }
    }
    #[test]
    fn split_tile_decode_round_trips_and_rejects_malformed() {
        let (tw, th) = (16usize, 12usize);
        let lw = tw.div_ceil(2);
        let lh = th.div_ceil(2);
        let mut encoded = Vec::new();
        let mut decoded = vec![0i32; tw * th];

        // Valid mixed LL + detail tile.
        let mixed: Vec<i32> = (0..tw * th).map(|i| ((i * 37) % 29) as i32 - 14).collect();
        let k_ll = encode_tile_split(&mixed, tw, th, &mut encoded);
        assert_ne!(k_ll, 255);
        assert_ne!(encoded[0], 255);
        decode_tile_split(&encoded, k_ll, tw, th, &mut decoded).unwrap();
        assert_eq!(decoded, mixed);

        // Zero-detail shorthand (k_det = 255).
        let mut ll_only = vec![0i32; tw * th];
        for y in 0..lh {
            for x in 0..lw {
                ll_only[y * tw + x] = ((x + y) % 9) as i32 - 4;
            }
        }
        ll_only[0] = 3;
        let k_ll_only = encode_tile_split(&ll_only, tw, th, &mut encoded);
        assert_ne!(k_ll_only, 255);
        assert_eq!(encoded[0], 255);
        decode_tile_split(&encoded, k_ll_only, tw, th, &mut decoded).unwrap();
        assert_eq!(decoded, ll_only);

        // All-zero shorthand (k_ll = 255, empty payload).
        let zeros = vec![0i32; tw * th];
        let k_zero = encode_tile_split(&zeros, tw, th, &mut encoded);
        assert_eq!(k_zero, 255);
        assert!(encoded.is_empty());
        decoded.fill(7);
        decode_tile_split(&encoded, 255, tw, th, &mut decoded).unwrap();
        assert_eq!(decoded, zeros);

        // Malformed and truncated inputs must fail cleanly.
        assert!(decode_tile_split(&[0], 255, tw, th, &mut decoded).is_err());
        assert!(decode_tile_split(&encoded, 13, tw, th, &mut decoded).is_err());
        assert!(decode_tile_split(&[], 0, tw, th, &mut decoded).is_err());
        assert!(decode_tile_split(&[13, 0xff], 0, tw, th, &mut decoded).is_err());

        let k_mixed = encode_tile_split(&mixed, tw, th, &mut encoded);
        let mut truncated = encoded.clone();
        truncated.pop();
        assert!(decode_tile_split(&truncated, k_mixed, tw, th, &mut decoded).is_err());
        let mut extra = encoded.clone();
        extra.push(0);
        assert!(decode_tile_split(&extra, k_mixed, tw, th, &mut decoded).is_err());

        // Nonzero trailing pad bit in an LL-only stream must be rejected.
        let mut pad_ll = vec![0i32; 4 * 4];
        pad_ll[0] = 1; // 4 LL zeros/small values: 1 -> zigzag 2 -> bits "001", rest "111" => 6 bits (2 pad bits)
        let k_pad = encode_tile_split(&pad_ll, 4, 4, &mut encoded);
        let mut small = vec![0i32; 16];
        decode_tile_split(&encoded, k_pad, 4, 4, &mut small).unwrap();
        *encoded.last_mut().unwrap() |= 1;
        assert!(decode_tile_split(&encoded, k_pad, 4, 4, &mut small).is_err());
    }
    #[test]
    fn near_lossless_rejects_zero_byte_tie() {
        use crate::Control;
        use std::sync::Arc;
        let v = Video {
            width: 64,
            height: 64,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let n = 64 * 64;
        let mut orig = [0i32; 64 * 64];
        let mut cand = [0i32; 64 * 64];
        let mut loss_bytes = Vec::new();
        let mut cand_bytes = Vec::new();
        // Build a sparse detail tile with k_det = 0 where keeping an exact multiple of 8 prevents
        // k_det = 255 shorthand; rounding a single detail coeff 1 -> 0 saves only 2 bits inside an
        // already-padded final byte, producing an exact byte-length tie against lossless.
        let mut found = false;
        for extra_ll in 0..8i32 {
            orig.fill(0);
            orig[0] = extra_ll;
            orig[40 * 64 + 40] = 1;
            orig[40 * 64 + 41] = 8;
            let _ = encode_tile_split(&orig, 64, 64, &mut loss_bytes);
            cand.copy_from_slice(&orig);
            cand[40 * 64 + 40] = 0;
            let _ = encode_tile_split(&cand, 64, 64, &mut cand_bytes);
            if cand_bytes.len() == loss_bytes.len() {
                found = true;
                break;
            }
        }
        assert!(found, "failed to construct zero-byte tie fixture");

        // Verify the inverse-transformed tile stays within 0..=255 around mid-grey 128.
        let mut spatial = orig;
        transform(&mut spatial, 64, 64, true);
        let size = v.size().unwrap();
        let prev = vec![128u8; size];
        let mut frame = vec![128u8; size];
        for i in 0..n {
            let px = 128 + spatial[i];
            assert!((0..=255).contains(&px));
            frame[i] = px as u8;
        }
        let mut recon = vec![0u8; size];
        let mut enc = Encoder::new(&v);
        let mut pool = TilePool::new(1, Arc::new(Control::new(100.0)));
        assert!(enc
            .encode(&frame, &prev, None, None, true, Some(&mut recon), &mut pool)
            .unwrap());
        assert_eq!(
            recon, frame,
            "zero-byte tie must retain exact lossless samples"
        );
    }
}
