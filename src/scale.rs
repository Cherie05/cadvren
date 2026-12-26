//! Center-aligned structure-tensor lifting with exact integer cell-mean projection.
use crate::{
    tiles::{Output, TilePool},
    Result, Video,
};
use std::sync::atomic::{AtomicU8, Ordering};
const TILE: usize = 64;
struct Scale<'a> {
    src: &'a [u8],
    video: &'a Video,
    dst: Output<'a>,
    previous: Option<(&'a [u8], &'a [u8])>,
    static_mask: Option<&'a [AtomicU8]>,
    scalar: bool,
}
fn count(v: &Video) -> usize {
    (v.width.div_ceil(TILE) * v.height.div_ceil(TILE))
        + 2 * ((v.width / 2).div_ceil(TILE) * (v.height / 2).div_ceil(TILE))
}
fn project(values: &mut [i32; 4], pixel: i32, lo: i32, hi: i32) {
    for v in values.iter_mut() {
        *v = (*v).clamp(lo, hi);
    }
    let difference = 4 * pixel - values.iter().sum::<i32>();
    if difference == 0 {
        return;
    }
    let correction = difference / 4;
    for v in values.iter_mut() {
        *v = (*v + correction).clamp(lo, hi);
    }
    let mut residual = 4 * pixel - values.iter().sum::<i32>();
    for value in values.iter_mut() {
        if residual == 0 {
            break;
        }
        let delta = residual.clamp(lo - *value, hi - *value);
        *value += delta;
        residual -= delta;
    }
    debug_assert_eq!(residual, 0);
}
fn tile(c: &Scale<'_>, mut index: usize) -> u64 {
    let original_index = index;
    let (mut si, mut di) = (0, 0);
    for (plane, (w, h)) in [
        (c.video.width, c.video.height),
        (c.video.width / 2, c.video.height / 2),
        (c.video.width / 2, c.video.height / 2),
    ]
    .into_iter()
    .enumerate()
    {
        let cols = w.div_ceil(TILE);
        let n = cols * h.div_ceil(TILE);
        let dw = w * 2;
        if index >= n {
            index -= n;
            si += w * h;
            di += w * h * 4;
            continue;
        }
        let tx = index % cols * TILE;
        let ty = index / cols * TILE;
        let tw = TILE.min(w - tx);
        let th = TILE.min(h - ty);
        if let Some((old_src, old_dst)) = c.previous {
            let x0 = tx.saturating_sub(2);
            let y0 = ty.saturating_sub(2);
            let xe = (tx + tw + 2).min(w);
            let ye = (ty + th + 2).min(h);
            if (y0..ye).all(|y| {
                crate::simd::differences(
                    &c.src[si + y * w + x0..si + y * w + xe],
                    &old_src[si + y * w + x0..si + y * w + xe],
                ) == (0, 0)
            }) {
                for y in 2 * ty..2 * (ty + th) {
                    let r = di + y * dw + 2 * tx..di + y * dw + 2 * (tx + tw);
                    // SAFETY: disjoint output tile rows owned exclusively by this worker.
                    unsafe {
                        c.dst.copy(r.start, &old_dst[r]);
                    }
                }
                if let Some(mask) = c.static_mask {
                    mask[original_index].store(1, Ordering::Relaxed);
                }
                return 1;
            }
        }
        if let Some(mask) = c.static_mask {
            mask[original_index].store(0, Ordering::Relaxed);
        }
        if c.previous.is_some() {
            for yy in (ty..ty + th).step_by(16) {
                for xx in (tx..tx + tw).step_by(16) {
                    rectangle::<16, 320, 324, 288>(
                        c,
                        plane,
                        w,
                        h,
                        si,
                        di,
                        xx,
                        yy,
                        16.min(tx + tw - xx),
                        16.min(ty + th - yy),
                    );
                }
            }
        } else {
            rectangle::<64, 4352, 4356, 4224>(c, plane, w, h, si, di, tx, ty, tw, th);
        }
        return 0;
    }
    unreachable!()
}
#[allow(clippy::too_many_arguments)]
fn rectangle<const SIDE: usize, const CUBIC: usize, const TENSOR: usize, const BOUNDS: usize>(
    c: &Scale<'_>,
    plane: usize,
    w: usize,
    h: usize,
    si: usize,
    di: usize,
    tx: usize,
    ty: usize,
    tw: usize,
    th: usize,
) {
    let dw = w * 2;
    if let Some((old_src, old_dst)) = c.previous {
        let x0 = tx.saturating_sub(2);
        let y0 = ty.saturating_sub(2);
        let xe = (tx + tw + 2).min(w);
        let ye = (ty + th + 2).min(h);
        if (y0..ye).all(|y| {
            c.src[si + y * w + x0..si + y * w + xe] == old_src[si + y * w + x0..si + y * w + xe]
        }) {
            for y in 2 * ty..2 * (ty + th) {
                let r = di + y * dw + 2 * tx..di + y * dw + 2 * (tx + tw);
                // SAFETY: disjoint output sub-rectangle owned exclusively by this worker.
                unsafe {
                    c.dst.copy(r.start, &old_dst[r]);
                }
            }
            return;
        }
    }
    let get = |x: isize, y: isize| {
        c.src[si + y.clamp(0, h as isize - 1) as usize * w + x.clamp(0, w as isize - 1) as usize]
            as i32
    };
    let mut horizontal_minus = [0i32; CUBIC];
    let mut horizontal_plus = [0i32; CUBIC];
    for yy in 0..th + 4 {
        let y = (ty as isize + yy as isize - 2).clamp(0, h as isize - 1) as usize;
        crate::simd::cubic_quarters(
            &c.src[si + y * w..si + (y + 1) * w],
            tx,
            &mut horizontal_minus[yy * SIDE..yy * SIDE + tw],
            &mut horizontal_plus[yy * SIDE..yy * SIDE + tw],
            c.scalar,
        );
    }
    // Build products once per source gradient, then sum horizontally in place.
    // Previously every output cell squared the same nine gradients again.
    let mut tensor_xx = [0i32; TENSOR];
    let mut tensor_xy = [0i32; TENSOR];
    let mut tensor_yy = [0i32; TENSOR];
    if plane == 0 {
        for yy in 0..th + 2 {
            for xx in 0..tw + 2 {
                let x = tx as isize + xx as isize - 1;
                let y = ty as isize + yy as isize - 1;
                let a = get(x - 1, y - 1);
                let b = get(x, y - 1);
                let cc = get(x + 1, y - 1);
                let d = get(x - 1, y);
                let e = get(x + 1, y);
                let f = get(x - 1, y + 1);
                let g = get(x, y + 1);
                let h = get(x + 1, y + 1);
                let gx = -a + cc - 2 * d + 2 * e - f + h;
                let gy = -a - 2 * b - cc + f + 2 * g + h;
                let i = yy * (SIDE + 2) + xx;
                tensor_xx[i] = gx * gx;
                tensor_xy[i] = gx * gy;
                tensor_yy[i] = gy * gy;
            }
        }
        for row in 0..th + 2 {
            for values in [&mut tensor_xx, &mut tensor_xy, &mut tensor_yy] {
                let base = row * (SIDE + 2);
                for x in 0..tw {
                    values[base + x] =
                        values[base + x] + values[base + x + 1] + values[base + x + 2];
                }
            }
        }
    }
    let mut local_min = [0u8; BOUNDS];
    let mut local_max = [0u8; BOUNDS];
    for yy in 0..th + 2 {
        let y = (ty as isize + yy as isize - 1).clamp(0, h as isize - 1) as usize;
        let row = &c.src[si + y * w..si + (y + 1) * w];
        for xx in 0..tw {
            let x = tx + xx;
            let a = row[x.saturating_sub(1)];
            let b = row[x];
            let d = row[(x + 1).min(w - 1)];
            local_min[yy * SIDE + xx] = a.min(b).min(d);
            local_max[yy * SIDE + xx] = a.max(b).max(d);
        }
    }
    let mut streamed = false;
    for yy in 0..th {
        let mut top = [0u8; 128];
        let mut bottom = [0u8; 128];
        for xx in 0..tw {
            let x = (tx + xx) as isize;
            let y = (ty + yy) as isize;
            let p = get(x, y);
            let i = yy * SIDE + xx;
            let lo = local_min[i]
                .min(local_min[i + SIDE])
                .min(local_min[i + 2 * SIDE]) as i32;
            let hi = local_max[i]
                .max(local_max[i + SIDE])
                .max(local_max[i + 2 * SIDE]) as i32;
            // A bounded cell with mean equal to a bound has a unique solution.
            if p == lo || p == hi {
                top[xx * 2] = p as u8;
                top[xx * 2 + 1] = p as u8;
                bottom[xx * 2] = p as u8;
                bottom[xx * 2 + 1] = p as u8;
                continue;
            }
            let i = yy * (SIDE + 2) + xx;
            let (jxx, jxy, jyy) = if plane == 0 {
                (
                    tensor_xx[i] + tensor_xx[i + SIDE + 2] + tensor_xx[i + 2 * (SIDE + 2)],
                    tensor_xy[i] + tensor_xy[i + SIDE + 2] + tensor_xy[i + 2 * (SIDE + 2)],
                    tensor_yy[i] + tensor_yy[i + SIDE + 2] + tensor_yy[i + 2 * (SIDE + 2)],
                )
            } else {
                (0, 0, 0)
            };
            let coherence = if plane == 0 {
                let numerator = (jxx - jyy).abs() as i64 + 2 * jxy.abs() as i64;
                let denominator = jxx as i64 + jyy as i64 + 1;
                if numerator >= denominator {
                    256
                } else {
                    (numerator * 256 / denominator) as i32
                }
            } else {
                0
            };
            let cubic = |rows: &[i32], lower: bool| {
                let r = yy * SIDE + xx;
                if !lower {
                    (-3 * rows[r] + 29 * rows[r + SIDE] + 111 * rows[r + 2 * SIDE]
                        - 9 * rows[r + 3 * SIDE]
                        + 8192)
                        >> 14
                } else {
                    (-9 * rows[r + SIDE] + 111 * rows[r + 2 * SIDE] + 29 * rows[r + 3 * SIDE]
                        - 3 * rows[r + 4 * SIDE]
                        + 8192)
                        >> 14
                }
            };
            let mut values = [
                cubic(&horizontal_minus, false),
                cubic(&horizontal_plus, false),
                cubic(&horizontal_minus, true),
                cubic(&horizontal_plus, true),
            ];
            if coherence != 0 {
                // Strong gx (jxx > jyy) means a vertical edge, so blend along the vertical tangent.
                let tangent = if jxx > jyy {
                    [
                        (values[0] + values[2] + 1) / 2,
                        (values[1] + values[3] + 1) / 2,
                        (values[0] + values[2] + 1) / 2,
                        (values[1] + values[3] + 1) / 2,
                    ]
                } else {
                    [
                        (values[0] + values[1] + 1) / 2,
                        (values[0] + values[1] + 1) / 2,
                        (values[2] + values[3] + 1) / 2,
                        (values[2] + values[3] + 1) / 2,
                    ]
                };
                if coherence == 256 {
                    values = tangent;
                } else {
                    for i in 0..4 {
                        values[i] =
                            (values[i] * (256 - coherence) + tangent[i] * coherence + 128) >> 8;
                    }
                }
            }
            project(&mut values, p, lo, hi);
            top[xx * 2] = values[0] as u8;
            top[xx * 2 + 1] = values[1] as u8;
            bottom[xx * 2] = values[2] as u8;
            bottom[xx * 2 + 1] = values[3] as u8;
        }
        // SAFETY: each tile exclusively owns these two nonoverlapping output rows.
        unsafe {
            streamed |= c.dst.row(di + 2 * (ty + yy) * dw + 2 * tx, &top[..tw * 2]);
            streamed |= c
                .dst
                .row(di + (2 * (ty + yy) + 1) * dw + 2 * tx, &bottom[..tw * 2]);
        }
    }
    if streamed {
        crate::simd::store_fence();
    }
}
pub fn upscale(src: &[u8], v: &Video, dst: &mut [u8]) {
    upscale_cached(src, v, dst, None);
}
pub fn upscale_cached(
    src: &[u8],
    v: &Video,
    dst: &mut [u8],
    previous: Option<(&[u8], &[u8])>,
) -> (u64, u64) {
    let c = Scale {
        src,
        video: v,
        dst: Output::new(dst),
        previous,
        static_mask: None,
        scalar: false,
    };
    let n = count(v);
    let reused = (0..n).map(|i| tile(&c, i)).sum();
    (reused, n as u64)
}
#[cfg(test)]
pub fn upscale_parallel(
    src: &[u8],
    v: &Video,
    dst: &mut [u8],
    previous: Option<(&[u8], &[u8])>,
    pool: &mut TilePool,
) -> Result<(u64, u64)> {
    upscale_parallel_with_mask(src, v, dst, previous, None, pool)
}
pub fn upscale_parallel_with_mask(
    src: &[u8],
    v: &Video,
    dst: &mut [u8],
    previous: Option<(&[u8], &[u8])>,
    static_mask: Option<&[AtomicU8]>,
    pool: &mut TilePool,
) -> Result<(u64, u64)> {
    let n = count(v);
    if let Some(mask) = static_mask {
        assert_eq!(mask.len(), n);
    }
    let c = Scale {
        src,
        video: v,
        dst: Output::new(dst),
        previous,
        static_mask,
        scalar: false,
    };
    Ok((pool.run(&c, n, tile)?, n as u64))
}
pub fn tile_count(v: &Video) -> usize {
    count(v)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_respects_neighbor_halo() {
        let v = Video {
            width: 130,
            height: 130,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let old = vec![40; v.size().unwrap()];
        let mut input = old.clone();
        input[64] = 200;
        let mut old_out = vec![0; v.doubled().unwrap().size().unwrap()];
        upscale(&old, &v, &mut old_out);
        let mut reference = old_out.clone();
        upscale(&input, &v, &mut reference);
        let mut cached = old_out.clone();
        let (skipped, total) = upscale_cached(&input, &v, &mut cached, Some((&old, &old_out)));
        assert_eq!(cached, reference);
        assert!(skipped > 0 && skipped < total);
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    #[test]
    fn box_downsampling_recovers_every_source_sample() {
        for (w, h) in [(2, 2), (6, 10), (130, 70)] {
            let v = Video {
                width: w,
                height: h,
                fps_num: 30,
                fps_den: 1,
                chroma: "420jpeg".into(),
            };
            let src: Vec<_> = (0..v.size().unwrap())
                .map(|i| ((i * 173 + i / 19) % 256) as u8)
                .collect();
            let mut dst = vec![0; v.doubled().unwrap().size().unwrap()];
            upscale(&src, &v, &mut dst);
            let (mut si, mut di) = (0, 0);
            for (pw, ph) in [(w, h), (w / 2, h / 2), (w / 2, h / 2)] {
                let dw = pw * 2;
                for y in 0..ph {
                    for x in 0..pw {
                        let o = di + 2 * y * dw + 2 * x;
                        let sum = dst[o] as u32
                            + dst[o + 1] as u32
                            + dst[o + dw] as u32
                            + dst[o + dw + 1] as u32;
                        assert_eq!(sum, 4 * src[si + y * pw + x] as u32);
                        let mut low = 255;
                        let mut high = 0;
                        for yy in y.saturating_sub(1)..=(y + 1).min(ph - 1) {
                            for xx in x.saturating_sub(1)..=(x + 1).min(pw - 1) {
                                let v = src[si + yy * pw + xx];
                                low = low.min(v);
                                high = high.max(v);
                            }
                        }
                        for offset in [o, o + 1, o + dw, o + dw + 1] {
                            assert!(
                                (low..=high).contains(&dst[offset]),
                                "local anti-ringing bound"
                            );
                        }
                    }
                }
                si += pw * ph;
                di += pw * ph * 4;
            }
        }
    }
}

#[cfg(test)]
mod backend_tests {
    use super::*;
    #[test]
    fn full_image_scalar_equals_dispatched() {
        let v = Video {
            width: 130,
            height: 70,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let src: Vec<_> = (0..v.size().unwrap())
            .map(|i| ((i * 137 + i / 43) % 256) as u8)
            .collect();
        let mut dispatched = vec![0; v.doubled().unwrap().size().unwrap()];
        let mut scalar = dispatched.clone();
        upscale(&src, &v, &mut dispatched);
        let context = Scale {
            src: &src,
            video: &v,
            dst: Output::new(&mut scalar),
            previous: None,
            static_mask: None,
            scalar: true,
        };
        for i in 0..count(&v) {
            tile(&context, i);
        }
        assert_eq!(dispatched, scalar);
    }
}
