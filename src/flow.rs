//! Four-level integer Gaussian pyramids and inverse-compositional patch flow.
//! Dense vectors are interpolated from the patch grid; both directions are solved.
use crate::{
    tiles::{Output, TilePool},
    Control, Result, Video,
};
use std::sync::{
    atomic::{AtomicU64, AtomicU8, Ordering},
    Arc,
};
const STEP: usize = 8;
const LEVELS: usize = 4;
const LIMIT: i32 = 64 * 256;
#[derive(Clone, Copy, Default, Debug)]
struct Motion {
    x: i32,
    y: i32,
}
fn pack(m: Motion) -> u64 {
    m.x as u32 as u64 | ((m.y as u32 as u64) << 32)
}
fn unpack(v: u64) -> Motion {
    Motion {
        x: v as u32 as i32,
        y: (v >> 32) as u32 as i32,
    }
}
struct Level {
    w: usize,
    h: usize,
    cols: usize,
    luma: Vec<u8>,
    vectors: Vec<AtomicU64>,
}
impl Level {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            cols: w.div_ceil(STEP),
            luma: vec![0; w * h],
            vectors: (0..w.div_ceil(STEP) * h.div_ceil(STEP))
                .map(|_| AtomicU64::new(0))
                .collect(),
        }
    }
    fn pixel(&self, x: i32, y: i32) -> i32 {
        self.luma[y.clamp(0, self.h as i32 - 1) as usize * self.w
            + x.clamp(0, self.w as i32 - 1) as usize] as i32
    }
    fn sample(&self, x: i32, y: i32) -> i32 {
        let xx = x.div_euclid(256);
        let yy = y.div_euclid(256);
        let fx = x.rem_euclid(256);
        let fy = y.rem_euclid(256);
        let a = (self.pixel(xx, yy) * (256 - fx) + self.pixel(xx + 1, yy) * fx + 128) >> 8;
        let b = (self.pixel(xx, yy + 1) * (256 - fx) + self.pixel(xx + 1, yy + 1) * fx + 128) >> 8;
        (a * (256 - fy) + b * fy + 128) >> 8
    }
    fn field(&self, x: i32, y: i32) -> Motion {
        let x = (x - (STEP / 2 * 256) as i32).div_euclid(STEP as i32);
        let y = (y - (STEP / 2 * 256) as i32).div_euclid(STEP as i32);
        let ix = x.div_euclid(256);
        let iy = y.div_euclid(256);
        let fx = x.rem_euclid(256) as i64;
        let fy = y.rem_euclid(256) as i64;
        let at = |xx: i32, yy: i32| {
            unpack(
                self.vectors[yy.clamp(0, self.h.div_ceil(STEP) as i32 - 1) as usize * self.cols
                    + xx.clamp(0, self.cols as i32 - 1) as usize]
                    .load(Ordering::Relaxed),
            )
        };
        let a = at(ix, iy);
        let b = at(ix + 1, iy);
        let c = at(ix, iy + 1);
        let d = at(ix + 1, iy + 1);
        let blend = |a: i32, b: i32, c: i32, d: i32| {
            let top = (a as i64 * (256 - fx) + b as i64 * fx + 128) >> 8;
            let bot = (c as i64 * (256 - fx) + d as i64 * fx + 128) >> 8;
            ((top * (256 - fy) + bot * fy + 128) >> 8) as i32
        };
        Motion {
            x: blend(a.x, b.x, c.x, d.x),
            y: blend(a.y, b.y, c.y, d.y),
        }
    }
}
pub struct Flow {
    width: usize,
    height: usize,
    tile_cols: usize,
    tile_rows: usize,
    unchanged: Vec<AtomicU8>,
    a: Vec<Level>,
    b: Vec<Level>,
}
impl Flow {
    pub fn new(v: &Video) -> Self {
        let create = || {
            let (mut w, mut h) = (v.width, v.height);
            (0..LEVELS)
                .map(|_| {
                    let level = Level::new(w, h);
                    w = w.div_ceil(2);
                    h = h.div_ceil(2);
                    level
                })
                .collect()
        };
        let tile_cols = v.width.div_ceil(64);
        let tile_rows = v.height.div_ceil(64);
        Self {
            width: v.width,
            height: v.height,
            tile_cols,
            tile_rows,
            unchanged: (0..tile_cols * tile_rows)
                .map(|_| AtomicU8::new(0))
                .collect(),
            a: create(),
            b: create(),
        }
    }
    pub fn estimate(&mut self, a: &[u8], b: &[u8], cut: f64, pool: &mut TilePool) -> Result<bool> {
        let luma = self.width * self.height;
        let difference = crate::simd::sad(&a[..luma], &b[..luma]);
        if difference as f64 / (luma as f64 * 255.0) >= cut {
            return Ok(true);
        }
        if difference == 0 {
            for level in [&self.a[0], &self.b[0]] {
                for vector in &level.vectors {
                    vector.store(0, Ordering::Relaxed);
                }
            }
            for flag in &self.unchanged {
                flag.store(1, Ordering::Relaxed);
            }
            return Ok(false);
        }
        self.a[0].luma.copy_from_slice(&a[..luma]);
        self.b[0].luma.copy_from_slice(&b[..luma]);
        for levels in [&mut self.a, &mut self.b] {
            for i in 1..LEVELS {
                let (prev, next) = levels.split_at_mut(i);
                let source = &prev[i - 1];
                let target = &mut next[0];
                let (w, h) = (target.w, target.h);
                let context = Pyramid {
                    source,
                    w,
                    h,
                    out: Output::new(&mut target.luma),
                };
                pool.run(&context, w.div_ceil(64) * h.div_ceil(64), gaussian_tile)?;
            }
        }
        for i in (0..LEVELS).rev() {
            for (pass, (source, target)) in [(&self.a, &self.b), (&self.b, &self.a)]
                .into_iter()
                .enumerate()
            {
                let context = Search {
                    a: &source[i],
                    b: &target[i],
                    parent: source.get(i + 1),
                    unchanged: if i == 0 && pass == 0 {
                        Some(&self.unchanged)
                    } else {
                        None
                    },
                };
                pool.run(
                    &context,
                    source[i].w.div_ceil(64) * source[i].h.div_ceil(64),
                    search_tile,
                )?;
            }
        }
        Ok(false)
    }
    pub fn render(
        &self,
        a: &[u8],
        b: &[u8],
        out: &mut [u8],
        factor: usize,
        pool: &mut TilePool,
    ) -> Result<()> {
        let c = Warp {
            flow: self,
            a,
            b,
            out: Output::new(out),
            factor,
        };
        pool.run(
            &c,
            warp_count(self.width * factor, self.height * factor),
            warp_tile,
        )?;
        Ok(())
    }
    pub fn midpoint(&mut self, a: &[u8], b: &[u8], out: &mut [u8], cut: f64) -> bool {
        let mut pool = TilePool::new(1, Arc::new(Control::new(100.0)));
        let cut = self
            .estimate(a, b, cut, &mut pool)
            .expect("valid frame buffers");
        if cut {
            out.copy_from_slice(a);
        } else {
            self.render(a, b, out, 1, &mut pool)
                .expect("valid frame buffers");
        }
        cut
    }
}
struct Pyramid<'a> {
    source: &'a Level,
    w: usize,
    h: usize,
    out: Output<'a>,
}
fn gaussian_tile(c: &Pyramid<'_>, index: usize) -> u64 {
    const K: [i32; 5] = [1, 4, 6, 4, 1];
    let x0 = index % c.w.div_ceil(64) * 64;
    let y0 = index / c.w.div_ceil(64) * 64;
    let mut streamed = false;
    for y in y0..(y0 + 64).min(c.h) {
        let mut row = [0u8; 64];
        for x in x0..(x0 + 64).min(c.w) {
            let mut sum = 0;
            for (dy, &ky) in K.iter().enumerate() {
                for (dx, &kx) in K.iter().enumerate() {
                    sum += c
                        .source
                        .pixel(2 * x as i32 + dx as i32 - 2, 2 * y as i32 + dy as i32 - 2)
                        * kx
                        * ky;
                }
            }
            row[x - x0] = ((sum + 128) >> 8) as u8;
        }
        // SAFETY: each worker owns a disjoint tile row within the pyramid output buffer.
        unsafe {
            streamed |= c.out.row(y * c.w + x0, &row[..64.min(c.w - x0)]);
        }
    }
    if streamed {
        crate::simd::store_fence();
    }
    0
}
struct Search<'a> {
    a: &'a Level,
    b: &'a Level,
    parent: Option<&'a Level>,
    unchanged: Option<&'a [AtomicU8]>,
}
fn search_tile(c: &Search<'_>, index: usize) -> u64 {
    let x0 = index % c.a.w.div_ceil(64) * 64;
    let y0 = index / c.a.w.div_ceil(64) * 64;
    let xe = (x0 + 64).min(c.a.w);
    let ye = (y0 + 64).min(c.a.h);
    let hx = x0.saturating_sub(4);
    let hy = y0.saturating_sub(4);
    let he = (xe + 4).min(c.a.w);
    let hv = (ye + 4).min(c.a.h);
    let unchanged = (hy..hv).all(|y| {
        crate::simd::differences(
            &c.a.luma[y * c.a.w + hx..y * c.a.w + he],
            &c.b.luma[y * c.b.w + hx..y * c.b.w + he],
        ) == (0, 0)
    });
    if let Some(flags) = c.unchanged {
        flags[index].store(u8::from(unchanged), Ordering::Relaxed);
    }
    let seed = if c.parent.is_none() && !unchanged {
        coarse_seed(c.a, c.b, x0, y0, xe, ye)
    } else {
        Motion::default()
    };
    for y in (y0..ye).step_by(STEP) {
        for x in (x0..xe).step_by(STEP) {
            let center_x = (x + STEP / 2).min(c.a.w - 1) as i32;
            let center_y = (y + STEP / 2).min(c.a.h - 1) as i32;
            let initial = if let Some(parent) = c.parent {
                let p = parent.field(center_x * 128, center_y * 128);
                Motion {
                    x: (p.x * 2).clamp(-LIMIT, LIMIT),
                    y: (p.y * 2).clamp(-LIMIT, LIMIT),
                }
            } else {
                seed
            };
            let motion = if unchanged {
                Motion::default()
            } else {
                inverse_patch(c.a, c.b, center_x, center_y, initial)
            };
            c.a.vectors[y / STEP * c.a.cols + x / STEP].store(pack(motion), Ordering::Relaxed);
        }
    }
    0
}
fn coarse_seed(a: &Level, b: &Level, x0: usize, y0: usize, xe: usize, ye: usize) -> Motion {
    let cost = |dx: i32, dy: i32| {
        let mut error = 0u64;
        for y in (y0..ye).step_by(2) {
            for x in (x0..xe).step_by(2) {
                error += (a.pixel(x as i32, y as i32) - b.pixel(x as i32 + dx, y as i32 + dy))
                    .unsigned_abs() as u64;
            }
        }
        error
    };
    let mut best = (0i32, 0i32, cost(0, 0));
    if best.2 == 0 {
        return Motion::default();
    }
    for y in (-8..=8i32).step_by(2) {
        for x in (-8..=8i32).step_by(2) {
            let score = cost(x, y);
            if score < best.2
                || (score == best.2 && x.abs() + y.abs() < best.0.abs() + best.1.abs())
            {
                best = (x, y, score);
            }
        }
    }
    let (cx, cy, _) = best;
    for y in cy - 1..=cy + 1 {
        for x in cx - 1..=cx + 1 {
            let score = cost(x, y);
            if score < best.2 {
                best = (x, y, score);
            }
        }
    }
    Motion {
        x: best.0 * 256,
        y: best.1 * 256,
    }
}
fn inverse_patch(a: &Level, b: &Level, cx: i32, cy: i32, initial: Motion) -> Motion {
    let mut template = [0i32; 64];
    let mut gx = [0i32; 64];
    let mut gy = [0i32; 64];
    let (mut xx, mut xy, mut yy) = (0i64, 0i64, 0i64);
    for dy in 0..8 {
        for dx in 0..8 {
            let x = cx + dx - 4;
            let y = cy + dy - 4;
            let i = (dy * 8 + dx) as usize;
            template[i] = a.pixel(x, y);
            gx[i] = (a.pixel(x + 1, y) - a.pixel(x - 1, y)) / 2;
            gy[i] = (a.pixel(x, y + 1) - a.pixel(x, y - 1)) / 2;
            xx += (gx[i] * gx[i]) as i64;
            xy += (gx[i] * gy[i]) as i64;
            yy += (gy[i] * gy[i]) as i64;
        }
    }
    if xx + yy < 16 {
        return initial;
    }
    let ridge = (xx + yy) / 1024 + 1;
    xx += ridge;
    yy += ridge;
    let det = xx * yy - xy * xy;
    if det <= 0 {
        return initial;
    }
    let mut motion = initial;
    let mut best = initial;
    let mut best_cost = u64::MAX;
    for _ in 0..8 {
        let (mut ex, mut ey, mut cost) = (0i64, 0i64, 0u64);
        for dy in 0..8 {
            for dx in 0..8 {
                let i = (dy * 8 + dx) as usize;
                let error = template[i]
                    - b.sample(
                        (cx + dx - 4) * 256 + motion.x,
                        (cy + dy - 4) * 256 + motion.y,
                    );
                ex += (gx[i] * error) as i64;
                ey += (gy[i] * error) as i64;
                cost += (error * error) as u64;
            }
        }
        if cost < best_cost {
            best_cost = cost;
            best = motion;
        } else {
            break;
        }
        let dx = ((yy * ex - xy * ey) * 256 / det).clamp(-512, 512) as i32;
        let dy = ((xx * ey - xy * ex) * 256 / det).clamp(-512, 512) as i32;
        if dx.abs() + dy.abs() <= 4 || cost == 0 {
            break;
        }
        motion.x = (motion.x + dx).clamp(-LIMIT, LIMIT);
        motion.y = (motion.y + dy).clamp(-LIMIT, LIMIT);
    }
    best
}
struct Warp<'a> {
    flow: &'a Flow,
    a: &'a [u8],
    b: &'a [u8],
    out: Output<'a>,
    factor: usize,
}
fn warp_count(w: usize, h: usize) -> usize {
    w.div_ceil(64) * h.div_ceil(64) + 2 * (w / 2).div_ceil(64) * (h / 2).div_ceil(64)
}
fn frame_sample(src: &[u8], offset: usize, w: usize, h: usize, qx: i32, qy: i32) -> u32 {
    let x = qx.div_euclid(256);
    let y = qy.div_euclid(256);
    let fx = qx.rem_euclid(256) as u32;
    let fy = qy.rem_euclid(256) as u32;
    let get = |x: i32, y: i32| {
        src[offset + y.clamp(0, h as i32 - 1) as usize * w + x.clamp(0, w as i32 - 1) as usize]
            as u32
    };
    let top = (get(x, y) * (256 - fx) + get(x + 1, y) * fx + 128) >> 8;
    let bottom = (get(x, y + 1) * (256 - fx) + get(x + 1, y + 1) * fx + 128) >> 8;
    (top * (256 - fy) + bottom * fy + 128) >> 8
}
fn sample_interior(src: &[u8], offset: usize, w: usize, qx: i32, qy: i32) -> u32 {
    let x = (qx >> 8) as usize;
    let y = (qy >> 8) as usize;
    let fx = (qx & 255) as u32;
    let fy = (qy & 255) as u32;
    let row0 = offset + y * w + x;
    let row1 = row0 + w;
    let top = (src[row0] as u32 * (256 - fx) + src[row0 + 1] as u32 * fx + 128) >> 8;
    let bottom = (src[row1] as u32 * (256 - fx) + src[row1 + 1] as u32 * fx + 128) >> 8;
    (top * (256 - fy) + bottom * fy + 128) >> 8
}
fn local_field(
    grid: &[Motion],
    gw: usize,
    gh: usize,
    gx0: usize,
    gy0: usize,
    x: i32,
    y: i32,
) -> Motion {
    let x = (x - (STEP / 2 * 256) as i32).div_euclid(STEP as i32);
    let y = (y - (STEP / 2 * 256) as i32).div_euclid(STEP as i32);
    let ix = x.div_euclid(256) - gx0 as i32;
    let iy = y.div_euclid(256) - gy0 as i32;
    let fx = x.rem_euclid(256) as i64;
    let fy = y.rem_euclid(256) as i64;
    let at = |xx: i32, yy: i32| {
        grid[yy.clamp(0, gh as i32 - 1) as usize * gw + xx.clamp(0, gw as i32 - 1) as usize]
    };
    let a = at(ix, iy);
    let b = at(ix + 1, iy);
    let c = at(ix, iy + 1);
    let d = at(ix + 1, iy + 1);
    let blend = |a: i32, b: i32, c: i32, d: i32| {
        let top = (a as i64 * (256 - fx) + b as i64 * fx + 128) >> 8;
        let bot = (c as i64 * (256 - fx) + d as i64 * fx + 128) >> 8;
        ((top * (256 - fy) + bot * fy + 128) >> 8) as i32
    };
    Motion {
        x: blend(a.x, b.x, c.x, d.x),
        y: blend(a.y, b.y, c.y, d.y),
    }
}
fn warp_tile(c: &Warp<'_>, mut index: usize) -> u64 {
    let width = c.flow.width * c.factor;
    let height = c.flow.height * c.factor;
    let mut offset = 0;
    for (plane, (w, h, chroma)) in [
        (width, height, 1),
        (width / 2, height / 2, 2),
        (width / 2, height / 2, 2),
    ]
    .into_iter()
    .enumerate()
    {
        let cols = w.div_ceil(64);
        let count = cols * h.div_ceil(64);
        if index >= count {
            index -= count;
            offset += w * h;
            continue;
        }
        let x0 = index % cols * 64;
        let y0 = index / cols * 64;
        let tw = 64.min(w - x0);
        let th = 64.min(h - y0);

        // Fast path 1: unchanged luma tile (source tile + 4px halo identical) copies straight from keyframe A.
        if plane == 0 {
            let sx0 = (x0 * chroma / c.factor) / 64;
            let sy0 = (y0 * chroma / c.factor) / 64;
            let sx1 =
                (((x0 + tw).saturating_sub(1) * chroma / c.factor) / 64).min(c.flow.tile_cols - 1);
            let sy1 =
                (((y0 + th).saturating_sub(1) * chroma / c.factor) / 64).min(c.flow.tile_rows - 1);
            let all_static = (sy0..=sy1).all(|sy| {
                (sx0..=sx1).all(|sx| {
                    c.flow.unchanged[sy * c.flow.tile_cols + sx].load(Ordering::Relaxed) != 0
                })
            });
            if all_static {
                let mut streamed = false;
                for y in y0..y0 + th {
                    let start = offset + y * w + x0;
                    // SAFETY: disjoint tile output row within bounds.
                    unsafe {
                        streamed |= c.out.row(start, &c.a[start..start + tw]);
                    }
                }
                if streamed {
                    crate::simd::store_fence();
                }
                return 0;
            }
        }

        // Load covering motion-grid nodes once into stack arrays (eliminates per-pixel atomics).
        let level = &c.flow.a[0];
        let back = &c.flow.b[0];
        let grid_rows = level.h.div_ceil(STEP);
        let gx0 = (x0 * chroma / c.factor).saturating_sub(STEP / 2) / STEP;
        let gy0 = (y0 * chroma / c.factor).saturating_sub(STEP / 2) / STEP;
        let gx1 = (((x0 + tw) * chroma / c.factor) / STEP + 2).min(level.cols);
        let gy1 = (((y0 + th) * chroma / c.factor) / STEP + 2).min(grid_rows);
        let gw = gx1 - gx0;
        let gh = gy1 - gy0;
        debug_assert!(gw <= 20 && gh <= 20);
        let mut grid_a = [Motion::default(); 400];
        let mut grid_b = [Motion::default(); 400];
        let mut first_a = Motion::default();
        let mut first_b = Motion::default();
        let mut zero = true;
        let mut uniform = true;
        for dy in 0..gh {
            let row_base = (gy0 + dy) * level.cols;
            for dx in 0..gw {
                let fa = unpack(level.vectors[row_base + gx0 + dx].load(Ordering::Relaxed));
                let fb = unpack(back.vectors[row_base + gx0 + dx].load(Ordering::Relaxed));
                if dy == 0 && dx == 0 {
                    first_a = fa;
                    first_b = fb;
                } else if fa.x != first_a.x
                    || fa.y != first_a.y
                    || fb.x != first_b.x
                    || fb.y != first_b.y
                {
                    uniform = false;
                }
                if (fa.x | fa.y | fb.x | fb.y) != 0 {
                    zero = false;
                }
                grid_a[dy * gw + dx] = fa;
                grid_b[dy * gw + dx] = fb;
            }
        }

        // Fast path 2: zero-motion tile uses direct SIMD avg_u8 with zero coordinate math.
        if zero {
            let mut streamed = false;
            let mut row = [0u8; 64];
            for y in y0..y0 + th {
                let start = offset + y * w + x0;
                crate::simd::avg_u8(
                    &c.a[start..start + tw],
                    &c.b[start..start + tw],
                    &mut row[..tw],
                    false,
                );
                // SAFETY: disjoint tile output row within bounds.
                unsafe {
                    streamed |= c.out.row(start, &row[..tw]);
                }
            }
            if streamed {
                crate::simd::store_fence();
            }
            return 0;
        }

        let block = if c.factor == 2 && plane == 0 { 16 } else { 8 };

        // Fast path 3: uniform motion across the entire tile uses contiguous SIMD bilinear warp.
        if uniform {
            let shift_ax = first_a.x * c.factor as i32 / (2 * chroma as i32);
            let shift_ay = first_a.y * c.factor as i32 / (2 * chroma as i32);
            let shift_bx = first_b.x * c.factor as i32 / (2 * chroma as i32);
            let shift_by = first_b.y * c.factor as i32 / (2 * chroma as i32);
            let adx = (-shift_ax).div_euclid(256);
            let ady = (-shift_ay).div_euclid(256);
            let afx = (-shift_ax).rem_euclid(256) as u16;
            let afy = (-shift_ay).rem_euclid(256) as u16;
            let bdx = (-shift_bx).div_euclid(256);
            let bdy = (-shift_by).div_euclid(256);
            let bfx = (-shift_bx).rem_euclid(256) as u16;
            let bfy = (-shift_by).rem_euclid(256) as u16;
            let a_in = x0 as i32 + adx >= 0
                && x0 as i32 + adx + (tw as i32) < w as i32
                && y0 as i32 + ady >= 0
                && y0 as i32 + ady + (th as i32) < h as i32;
            let b_in = x0 as i32 + bdx >= 0
                && x0 as i32 + bdx + (tw as i32) < w as i32
                && y0 as i32 + bdy >= 0
                && y0 as i32 + bdy + (th as i32) < h as i32;
            let sx_min = (x0 * chroma * 256 / c.factor) as i32;
            let sy_min = (y0 * chroma * 256 / c.factor) as i32;
            let sx_max = ((x0 + tw - 1) * chroma * 256 / c.factor) as i32;
            let sy_max = ((y0 + th - 1) * chroma * 256 / c.factor) as i32;
            let mut occl_uniform = true;
            let mut good_a = false;
            let mut good_b = false;
            let mut check = |idx: usize, sx: i32, sy: i32| {
                let of = back.field(sx + first_a.x, sy + first_a.y);
                let ob = level.field(sx + first_b.x, sy + first_b.y);
                let ga = (first_a.x + of.x).abs() + (first_a.y + of.y).abs() <= 512;
                let gb = (first_b.x + ob.x).abs() + (first_b.y + ob.y).abs() <= 512;
                if idx == 0 {
                    good_a = ga;
                    good_b = gb;
                    true
                } else {
                    ga == good_a && gb == good_b
                }
            };
            // Check both tile corners and every interior motion-patch sub-block center
            // so interior disocclusions fall back to per-sub-block occlusion handling.
            let mut sample_idx = 0usize;
            for (sx, sy) in [
                (sx_min, sy_min),
                (sx_max, sy_min),
                (sx_min, sy_max),
                (sx_max, sy_max),
            ] {
                if !check(sample_idx, sx, sy) {
                    occl_uniform = false;
                    break;
                }
                sample_idx += 1;
            }
            if occl_uniform {
                'interior: for by in (0..th).step_by(block) {
                    let bh = block.min(th - by);
                    let cy = (y0 + by + bh / 2).min(h - 1);
                    let sy = (cy * chroma * 256 / c.factor) as i32;
                    for bx in (0..tw).step_by(block) {
                        let bw = block.min(tw - bx);
                        let cx = (x0 + bx + bw / 2).min(w - 1);
                        let sx = (cx * chroma * 256 / c.factor) as i32;
                        if !check(sample_idx, sx, sy) {
                            occl_uniform = false;
                            break 'interior;
                        }
                        sample_idx += 1;
                    }
                }
            }
            if a_in && b_in && occl_uniform {
                let mut streamed = false;
                let mut row = [0u8; 64];
                for y in y0..y0 + th {
                    let ar0 = offset + (y as i32 + ady) as usize * w + (x0 as i32 + adx) as usize;
                    let br0 = offset + (y as i32 + bdy) as usize * w + (x0 as i32 + bdx) as usize;
                    if good_a && good_b {
                        crate::simd::blend_bilinear(
                            &c.a[ar0..ar0 + tw + 1],
                            &c.a[ar0 + w..ar0 + w + tw + 1],
                            afx,
                            afy,
                            &c.b[br0..br0 + tw + 1],
                            &c.b[br0 + w..br0 + w + tw + 1],
                            bfx,
                            bfy,
                            &mut row[..tw],
                            false,
                        );
                    } else if good_b {
                        crate::simd::sample_bilinear_single(
                            &c.b[br0..br0 + tw + 1],
                            &c.b[br0 + w..br0 + w + tw + 1],
                            bfx,
                            bfy,
                            &mut row[..tw],
                            false,
                        );
                    } else {
                        crate::simd::sample_bilinear_single(
                            &c.a[ar0..ar0 + tw + 1],
                            &c.a[ar0 + w..ar0 + w + tw + 1],
                            afx,
                            afy,
                            &mut row[..tw],
                            false,
                        );
                    }
                    // SAFETY: disjoint tile output row within bounds.
                    unsafe {
                        streamed |= c.out.row(offset + y * w + x0, &row[..tw]);
                    }
                }
                if streamed {
                    crate::simd::store_fence();
                }
                return 0;
            }
        }

        // General path: evaluate motion and occlusion once per motion-patch sub-block
        // (16x16 luma / 8x8 chroma at 4K; 8x8 at 1x) and run contiguous SIMD bilinear warps.
        let mut row = [0u8; 64];
        let w_lim = (w as i32 - 1) * 256;
        let h_lim = (h as i32 - 1) * 256;
        for by in (0..th).step_by(block) {
            let bh = block.min(th - by);
            let y_base = y0 + by;
            let cy = (y_base + bh / 2).min(h - 1);
            let sy = (cy * chroma * 256 / c.factor) as i32;
            for bx in (0..tw).step_by(block) {
                let bw = block.min(tw - bx);
                let x_base = x0 + bx;
                let cx = (x_base + bw / 2).min(w - 1);
                let sx = (cx * chroma * 256 / c.factor) as i32;
                let f = local_field(&grid_a, gw, gh, gx0, gy0, sx, sy);
                let b = local_field(&grid_b, gw, gh, gx0, gy0, sx, sy);
                let opposite_f = back.field(sx + f.x, sy + f.y);
                let opposite_b = level.field(sx + b.x, sy + b.y);
                let good_a = (f.x + opposite_f.x).abs() + (f.y + opposite_f.y).abs() <= 512;
                let good_b = (b.x + opposite_b.x).abs() + (b.y + opposite_b.y).abs() <= 512;
                let shift_ax = f.x * c.factor as i32 / (2 * chroma as i32);
                let shift_ay = f.y * c.factor as i32 / (2 * chroma as i32);
                let shift_bx = b.x * c.factor as i32 / (2 * chroma as i32);
                let shift_by = b.y * c.factor as i32 / (2 * chroma as i32);
                let adx = (-shift_ax).div_euclid(256);
                let ady = (-shift_ay).div_euclid(256);
                let afx = (-shift_ax).rem_euclid(256) as u16;
                let afy = (-shift_ay).rem_euclid(256) as u16;
                let bdx = (-shift_bx).div_euclid(256);
                let bdy = (-shift_by).div_euclid(256);
                let bfx = (-shift_bx).rem_euclid(256) as u16;
                let bfy = (-shift_by).rem_euclid(256) as u16;
                let a_in = x_base as i32 + adx >= 0
                    && x_base as i32 + adx + (bw as i32) < w as i32
                    && y_base as i32 + ady >= 0
                    && y_base as i32 + ady + (bh as i32) < h as i32;
                let b_in = x_base as i32 + bdx >= 0
                    && x_base as i32 + bdx + (bw as i32) < w as i32
                    && y_base as i32 + bdy >= 0
                    && y_base as i32 + bdy + (bh as i32) < h as i32;
                if a_in && b_in {
                    for dy in 0..bh {
                        let y = y_base + dy;
                        let ar0 =
                            offset + (y as i32 + ady) as usize * w + (x_base as i32 + adx) as usize;
                        let br0 =
                            offset + (y as i32 + bdy) as usize * w + (x_base as i32 + bdx) as usize;
                        let dst = &mut row[..bw];
                        if good_a && good_b {
                            crate::simd::blend_bilinear(
                                &c.a[ar0..ar0 + bw + 1],
                                &c.a[ar0 + w..ar0 + w + bw + 1],
                                afx,
                                afy,
                                &c.b[br0..br0 + bw + 1],
                                &c.b[br0 + w..br0 + w + bw + 1],
                                bfx,
                                bfy,
                                dst,
                                false,
                            );
                        } else if good_b {
                            crate::simd::sample_bilinear_single(
                                &c.b[br0..br0 + bw + 1],
                                &c.b[br0 + w..br0 + w + bw + 1],
                                bfx,
                                bfy,
                                dst,
                                false,
                            );
                        } else {
                            crate::simd::sample_bilinear_single(
                                &c.a[ar0..ar0 + bw + 1],
                                &c.a[ar0 + w..ar0 + w + bw + 1],
                                afx,
                                afy,
                                dst,
                                false,
                            );
                        }
                        // SAFETY: disjoint tile sub-block row within bounds.
                        unsafe {
                            c.out.copy(offset + y * w + x_base, dst);
                        }
                    }
                } else {
                    for dy in 0..bh {
                        let y = y_base + dy;
                        for (dx, slot) in row.iter_mut().enumerate().take(bw) {
                            let x = x_base + dx;
                            let aqx = x as i32 * 256 - shift_ax;
                            let aqy = y as i32 * 256 - shift_ay;
                            let bqx = x as i32 * 256 - shift_bx;
                            let bqy = y as i32 * 256 - shift_by;
                            let aa = if aqx >= 0 && aqx < w_lim && aqy >= 0 && aqy < h_lim {
                                sample_interior(c.a, offset, w, aqx, aqy)
                            } else {
                                frame_sample(c.a, offset, w, h, aqx, aqy)
                            };
                            let bb = if bqx >= 0 && bqx < w_lim && bqy >= 0 && bqy < h_lim {
                                sample_interior(c.b, offset, w, bqx, bqy)
                            } else {
                                frame_sample(c.b, offset, w, h, bqx, bqy)
                            };
                            *slot = if good_a && good_b {
                                (aa + bb).div_ceil(2) as u8
                            } else if good_b {
                                bb as u8
                            } else {
                                aa as u8
                            };
                        }
                        // SAFETY: disjoint tile sub-block row within bounds.
                        unsafe {
                            c.out.copy(offset + y * w + x_base, &row[..bw]);
                        }
                    }
                }
            }
        }
        return 0;
    }
    unreachable!()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn follows_horizontal_translation() {
        let video = Video {
            width: 64,
            height: 64,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let mut a = vec![128; video.size().unwrap()];
        let mut b = a.clone();
        for y in 0..64 {
            for x in 0..64 {
                a[y * 64 + x] = ((x * 37 + y * 73 + x * y * 17) % 256) as u8;
            }
        }
        for y in 0..64 {
            for x in 0usize..64 {
                b[y * 64 + x] = a[y * 64 + x.saturating_sub(4)];
            }
        }
        let mut result = vec![0; a.len()];
        let mut flow = Flow::new(&video);
        flow.midpoint(&a, &b, &mut result, 1.0);
        let (mut compensated, mut blended) = (0u64, 0u64);
        for y in 20..44 {
            for x in 20..44 {
                let expected = a[y * 64 + x - 2];
                let average = (a[y * 64 + x] as u16 + b[y * 64 + x] as u16).div_ceil(2) as u8;
                compensated += result[y * 64 + x].abs_diff(expected) as u64;
                blended += average.abs_diff(expected) as u64;
            }
        }
        assert!(
            compensated < blended / 2,
            "motion error {compensated}, blend error {blended}"
        );
    }
    #[test]
    fn tracks_thirty_two_pixel_translation_without_double_shape() {
        let v = Video {
            width: 256,
            height: 128,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let mut a = vec![128; v.size().unwrap()];
        let mut b = a.clone();
        a[..256 * 128].fill(16);
        b[..256 * 128].fill(16);
        for y in 40..88 {
            for x in 64..112 {
                let value = 180 + ((x * 17 + y * 13) % 60) as u8;
                a[y * 256 + x] = value;
                b[y * 256 + x + 32] = value;
            }
        }
        let mut out = vec![0; a.len()];
        let mut flow = Flow::new(&v);
        assert!(!flow.midpoint(&a, &b, &mut out, 0.15));
        let mut error = 0u64;
        let mut count = 0;
        for y in 48..80 {
            for x in 88..120 {
                error += out[y * 256 + x].abs_diff(a[y * 256 + x - 16]) as u64;
                count += 1;
            }
        }
        assert!(error / count < 8, "mean midpoint error {}", error / count);
        let ghosts = (40..88)
            .flat_map(|y| (64..78).map(move |x| y * 256 + x))
            .filter(|&i| out[i] > 80)
            .count();
        assert!(ghosts < 48, "old-position ghost pixels {ghosts}");
    }
    #[test]
    fn uniform_tile_detects_interior_occlusion() {
        let v = Video {
            width: 128,
            height: 64,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let mut a = vec![128; v.size().unwrap()];
        let mut b = vec![128; v.size().unwrap()];
        a[..128 * 64].fill(20);
        b[..128 * 64].fill(220);
        let flow = Flow::new(&v);
        let cols = flow.a[0].cols;
        let rows = flow.a[0].h.div_ceil(STEP);
        let fwd = Motion { x: 16 * 256, y: 0 };
        let rev = Motion { x: -16 * 256, y: 0 };
        for y in 0..rows {
            for x in 0..cols {
                flow.a[0].vectors[y * cols + x].store(pack(fwd), Ordering::Relaxed);
                flow.b[0].vectors[y * cols + x].store(pack(rev), Ordering::Relaxed);
            }
        }
        // Inject an interior reverse-flow inconsistency at the center of tile (0..64, 0..64)
        // shifted by +16 px (x=48, y=32 -> grid node gx=6, gy=4). The 4 tile corners stay consistent.
        let bad = Motion {
            x: 16 * 256,
            y: 16 * 256,
        };
        flow.b[0].vectors[4 * cols + 6].store(pack(bad), Ordering::Relaxed);

        let mut out = vec![0; a.len()];
        let mut pool = TilePool::new(1, Arc::new(Control::new(100.0)));
        flow.render(&a, &b, &mut out, 1, &mut pool).unwrap();
        // Interior pixel at (32, 32) has good_a=false, good_b=true -> must pick frame B (220), not blend (120).
        assert_eq!(out[32 * 128 + 32], 220);
        // Corner pixel at (0, 0) remains bidirectionally consistent -> blends (20 + 220) / 2 = 120.
        assert_eq!(out[0], 120);
    }
}
