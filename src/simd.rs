//! Runtime-dispatched luma difference reduction used by scene detection.
pub fn sad(a: &[u8], b: &[u8]) -> u64 {
    assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: feature is checked at runtime and both slices have equal length.
        return unsafe { avx2(a, b) };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: feature is checked at runtime and both slices have equal length.
        return unsafe { neon(a, b) };
    }
    scalar(a, b)
}
fn scalar(a: &[u8], b: &[u8]) -> u64 {
    a.iter().zip(b).map(|(&x, &y)| x.abs_diff(y) as u64).sum()
}
/// # Safety
/// Caller must ensure AVX2 is supported and `a.len() == b.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn avx2(a: &[u8], b: &[u8]) -> u64 {
    use std::arch::x86_64::*;
    let mut sum = _mm256_setzero_si256();
    let chunks = a.len() / 32;
    for i in 0..chunks {
        // SAFETY: each unaligned load is within its slice and AVX2 is enabled.
        let x = unsafe { _mm256_loadu_si256(a.as_ptr().add(i * 32).cast()) };
        let y = unsafe { _mm256_loadu_si256(b.as_ptr().add(i * 32).cast()) };
        sum = _mm256_add_epi64(sum, _mm256_sad_epu8(x, y));
    }
    let mut lanes = [0u64; 4];
    // SAFETY: lanes holds exactly 32 writable bytes.
    unsafe {
        _mm256_storeu_si256(lanes.as_mut_ptr().cast(), sum);
    }
    lanes.iter().sum::<u64>() + scalar(&a[chunks * 32..], &b[chunks * 32..])
}
/// # Safety
/// Caller must ensure NEON is supported and `a.len() == b.len()`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn neon(a: &[u8], b: &[u8]) -> u64 {
    use std::arch::aarch64::*;
    let chunks = a.len() / 16;
    let mut sum = 0u64;
    for i in 0..chunks {
        // SAFETY: each load is within its slice and NEON is enabled.
        let x = unsafe { vld1q_u8(a.as_ptr().add(i * 16)) };
        let y = unsafe { vld1q_u8(b.as_ptr().add(i * 16)) };
        let sums = vpaddlq_u32(vpaddlq_u16(vpaddlq_u8(vabdq_u8(x, y))));
        sum += vgetq_lane_u64::<0>(sums) + vgetq_lane_u64::<1>(sums);
    }
    sum + scalar(&a[chunks * 16..], &b[chunks * 16..])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dispatch_matches_scalar_for_varied_lengths() {
        for n in 0..300 {
            let a: Vec<u8> = (0..n).map(|x| (x * 17) as u8).collect();
            let b: Vec<u8> = (0..n).map(|x| (x * 43 + 13) as u8).collect();
            assert_eq!(sad(&a, &b), scalar(&a, &b));
        }
    }
}

/// Four-tap Catmull-Rom samples at x±1/4, in Q7. Interior AVX2 lanes
/// and boundary scalar arithmetic use the same integer coefficients.
pub fn cubic_quarters(
    row: &[u8],
    x: usize,
    minus: &mut [i32],
    plus: &mut [i32],
    scalar_only: bool,
) {
    assert_eq!(minus.len(), plus.len());
    assert!(x + minus.len() <= row.len());
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = !scalar_only && std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "aarch64")]
    let use_neon = !scalar_only && std::arch::is_aarch64_feature_detected!("neon");
    let mut i = 0;
    while i < minus.len() {
        let xx = x + i;
        #[cfg(target_arch = "x86_64")]
        if use_avx2 && xx >= 2 && xx + 10 <= row.len() && i + 8 <= minus.len() {
            // SAFETY: checked source load range, feature and output capacity.
            unsafe {
                cubic_avx2(
                    row.as_ptr().add(xx),
                    minus.as_mut_ptr().add(i),
                    plus.as_mut_ptr().add(i),
                );
            }
            i += 8;
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if use_neon && xx >= 2 && xx + 10 <= row.len() && i + 4 <= minus.len() {
            // SAFETY: checked source load range, feature and output capacity.
            unsafe {
                cubic_neon(
                    row.as_ptr().add(xx),
                    minus.as_mut_ptr().add(i),
                    plus.as_mut_ptr().add(i),
                );
            }
            i += 4;
            continue;
        }
        let get = |d: isize| row[xx.saturating_add_signed(d).min(row.len() - 1)] as i32;
        minus[i] = -3 * get(-2) + 29 * get(-1) + 111 * get(0) - 9 * get(1);
        plus[i] = -9 * get(-1) + 111 * get(0) + 29 * get(1) - 3 * get(2);
        i += 1;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = scalar_only;
}
/// # Safety
/// Caller must ensure AVX2 is supported, `src - 2 .. src + 10` is readable, and `minus`/`plus` hold 8 `i32`s.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn cubic_avx2(src: *const u8, minus: *mut i32, plus: *mut i32) {
    use std::arch::x86_64::*;
    // SAFETY: caller validated all five unaligned 8-byte ranges and destinations.
    unsafe {
        let load = |d: isize| _mm256_cvtepu8_epi32(_mm_loadl_epi64(src.offset(d).cast()));
        let mul = |v, c| _mm256_mullo_epi32(v, _mm256_set1_epi32(c));
        let a = load(-2);
        let b = load(-1);
        let c = load(0);
        let d = load(1);
        let e = load(2);
        let left = _mm256_add_epi32(
            _mm256_add_epi32(mul(a, -3), mul(b, 29)),
            _mm256_add_epi32(mul(c, 111), mul(d, -9)),
        );
        let right = _mm256_add_epi32(
            _mm256_add_epi32(mul(b, -9), mul(c, 111)),
            _mm256_add_epi32(mul(d, 29), mul(e, -3)),
        );
        _mm256_storeu_si256(minus.cast(), left);
        _mm256_storeu_si256(plus.cast(), right);
    }
}
/// # Safety
/// Caller must ensure NEON is supported, `src - 2 .. src + 10` is readable, and `minus`/`plus` hold 4 `i32`s.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn cubic_neon(src: *const u8, minus: *mut i32, plus: *mut i32) {
    use std::arch::aarch64::*;
    // SAFETY: caller validated all five unaligned 8-byte ranges and destinations.
    unsafe {
        let load = |d: isize| {
            vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(vmovl_u8(vld1_u8(src.offset(d))))))
        };
        let a = load(-2);
        let b = load(-1);
        let c = load(0);
        let d = load(1);
        let e = load(2);
        let left = vaddq_s32(
            vaddq_s32(vmulq_n_s32(a, -3), vmulq_n_s32(b, 29)),
            vaddq_s32(vmulq_n_s32(c, 111), vmulq_n_s32(d, -9)),
        );
        let right = vaddq_s32(
            vaddq_s32(vmulq_n_s32(b, -9), vmulq_n_s32(c, 111)),
            vaddq_s32(vmulq_n_s32(d, 29), vmulq_n_s32(e, -3)),
        );
        vst1q_s32(minus, left);
        vst1q_s32(plus, right);
    }
}
/// # Safety
/// Caller exclusively owns `dst[0..src.len()]`. Returns whether streaming stores were used.
pub unsafe fn store_row(dst: *mut u8, src: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2")
        && (dst as usize).is_multiple_of(32)
        && src.len().is_multiple_of(32)
    {
        // SAFETY: caller grants writable length and alignment is checked.
        unsafe {
            stream_avx2(dst, src);
        }
        return true;
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon")
        && (dst as usize).is_multiple_of(16)
        && src.len().is_multiple_of(32)
    {
        // SAFETY: checked alignment, source length and runtime NEON feature.
        unsafe {
            stream_neon(dst, src);
        }
        return true;
    }
    // SAFETY: caller provides a disjoint destination of sufficient length.
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len());
    }
    false
}
/// # Safety
/// Caller must ensure AVX2 is supported and `dst` is 32-byte aligned for `src.len()` writable bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn stream_avx2(dst: *mut u8, src: &[u8]) {
    use std::arch::x86_64::*;
    for i in (0..src.len()).step_by(32) {
        // SAFETY: each store is aligned and within the caller's output rectangle.
        unsafe {
            _mm256_stream_si256(
                dst.add(i).cast(),
                _mm256_loadu_si256(src.as_ptr().add(i).cast()),
            );
        }
    }
}
/// # Safety
/// Caller must ensure NEON is supported and `dst` is 16-byte aligned for `src.len()` writable bytes.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn stream_neon(dst: *mut u8, src: &[u8]) {
    use std::arch::aarch64::*;
    for i in (0..src.len()).step_by(32) {
        // SAFETY: each pair addresses exactly 32 exclusive writable bytes.
        unsafe {
            let a = vld1q_u8(src.as_ptr().add(i));
            let b = vld1q_u8(src.as_ptr().add(i + 16));
            std::arch::asm!("stnp {a:q}, {b:q}, [{p}]",a=in(vreg) a,b=in(vreg) b,p=in(reg) dst.add(i),options(nostack,preserves_flags));
        }
    }
}
pub fn store_fence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is baseline on x86_64; orders this worker's streaming stores.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: store barrier has no pointer or stack operands.
    unsafe {
        std::arch::asm!("dmb ishst", options(nostack, preserves_flags));
    }
}

/// Reversible 5/3 prediction: packed high-pass coefficients from interleaved samples.
pub fn lifting_predict(line: &[i32], high: &mut [i32], inverse: bool, scalar_only: bool) {
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = !scalar_only && std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "aarch64")]
    let use_neon = !scalar_only && std::arch::is_aarch64_feature_detected!("neon");
    let mut i = 0;
    while i < high.len() {
        #[cfg(target_arch = "x86_64")]
        if use_avx2
            && i + 8 <= high.len()
            && ((!inverse && 2 * i + 16 < line.len()) || (inverse && i + 8 < line.len()))
        {
            // SAFETY: AVX2 verified above; bounds ensure all gather/load/store indices are in range.
            unsafe {
                lifting_predict_avx2(line.as_ptr(), high.as_mut_ptr(), i, inverse);
            }
            i += 8;
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if use_neon
            && i + 4 <= high.len()
            && ((!inverse && 2 * i + 10 <= line.len()) || (inverse && i + 4 < line.len()))
        {
            // SAFETY: NEON verified above; bounds ensure all load/store indices are in range.
            unsafe {
                lifting_predict_neon(line.as_ptr(), high.as_mut_ptr(), i, inverse);
            }
            i += 4;
            continue;
        }
        if inverse {
            high[i] += (line[i] + line[(i + 1).min(line.len() - 1)]) >> 1;
        } else {
            high[i] = line[2 * i + 1]
                - ((line[2 * i] + line[(2 * i + 2).min(line.len() - 1 - (line.len() - 1) % 2)])
                    >> 1);
        }
        i += 1;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = scalar_only;
}
pub fn lifting_update(
    line: &[i32],
    high: &[i32],
    low: &mut [i32],
    inverse: bool,
    scalar_only: bool,
) {
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = !scalar_only && std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "aarch64")]
    let use_neon = !scalar_only && std::arch::is_aarch64_feature_detected!("neon");
    let mut i = 0;
    while i < low.len() {
        #[cfg(target_arch = "x86_64")]
        if use_avx2 && i >= 1 && i + 8 <= high.len() && (inverse || 2 * i + 16 <= line.len()) {
            // SAFETY: AVX2 verified above; bounds ensure `i - 1..i + 8` in `high` and line loads are in range.
            unsafe {
                lifting_update_avx2(line.as_ptr(), high.as_ptr(), low.as_mut_ptr(), i, inverse);
            }
            i += 8;
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if use_neon && i >= 1 && i + 4 <= high.len() && (inverse || 2 * i + 8 <= line.len()) {
            // SAFETY: NEON verified above; bounds ensure `i - 1..i + 4` in `high` and line loads are in range.
            unsafe {
                lifting_update_neon(line.as_ptr(), high.as_ptr(), low.as_mut_ptr(), i, inverse);
            }
            i += 4;
            continue;
        }
        let delta = (high[i.saturating_sub(1)] + high[i.min(high.len() - 1)] + 2) >> 2;
        low[i] = if inverse {
            line[i] - delta
        } else {
            line[2 * i] + delta
        };
        i += 1;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = scalar_only;
}
/// # Safety
/// Caller must ensure AVX2 support and valid element bounds for `line` and `high[i..i+8]`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn lifting_predict_avx2(line: *const i32, high: *mut i32, i: usize, inverse: bool) {
    use std::arch::x86_64::*;
    // SAFETY: caller validated all input/output pointer ranges and AVX2 availability.
    unsafe {
        let (a, b, v) = if inverse {
            (
                _mm256_loadu_si256(line.add(i).cast()),
                _mm256_loadu_si256(line.add(i + 1).cast()),
                _mm256_loadu_si256(high.add(i).cast()),
            )
        } else {
            let index = _mm256_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14);
            let ptr = line.add(2 * i);
            (
                _mm256_i32gather_epi32::<4>(ptr, index),
                _mm256_i32gather_epi32::<4>(ptr.add(2), index),
                _mm256_i32gather_epi32::<4>(ptr.add(1), index),
            )
        };
        let prediction = _mm256_srai_epi32::<1>(_mm256_add_epi32(a, b));
        let out = if inverse {
            _mm256_add_epi32(v, prediction)
        } else {
            _mm256_sub_epi32(v, prediction)
        };
        _mm256_storeu_si256(high.add(i).cast(), out);
    }
}
/// # Safety
/// Caller must ensure AVX2 support and valid element bounds for `line`, `high[i-1..i+8]`, and `low[i..i+8]`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn lifting_update_avx2(
    line: *const i32,
    high: *const i32,
    low: *mut i32,
    i: usize,
    inverse: bool,
) {
    use std::arch::x86_64::*;
    // SAFETY: caller validated all input/output pointer ranges and AVX2 availability.
    unsafe {
        let a = _mm256_loadu_si256(high.add(i - 1).cast());
        let b = _mm256_loadu_si256(high.add(i).cast());
        let delta = _mm256_srai_epi32::<2>(_mm256_add_epi32(
            _mm256_add_epi32(a, b),
            _mm256_set1_epi32(2),
        ));
        let value = if inverse {
            _mm256_loadu_si256(line.add(i).cast())
        } else {
            _mm256_i32gather_epi32::<4>(
                line.add(2 * i),
                _mm256_setr_epi32(0, 2, 4, 6, 8, 10, 12, 14),
            )
        };
        let out = if inverse {
            _mm256_sub_epi32(value, delta)
        } else {
            _mm256_add_epi32(value, delta)
        };
        _mm256_storeu_si256(low.add(i).cast(), out);
    }
}
/// # Safety
/// Caller must ensure NEON support and valid element bounds for `line` and `high[i..i+4]`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn lifting_predict_neon(line: *const i32, high: *mut i32, i: usize, inverse: bool) {
    use std::arch::aarch64::*;
    // SAFETY: caller validated all input/output pointer ranges and NEON availability.
    unsafe {
        let (a, b, v) = if inverse {
            (
                vld1q_s32(line.add(i)),
                vld1q_s32(line.add(i + 1)),
                vld1q_s32(high.add(i)),
            )
        } else {
            let first = vld2q_s32(line.add(2 * i));
            let next = vld2q_s32(line.add(2 * i + 2));
            (first.0, next.0, first.1)
        };
        let prediction = vshrq_n_s32::<1>(vaddq_s32(a, b));
        let out = if inverse {
            vaddq_s32(v, prediction)
        } else {
            vsubq_s32(v, prediction)
        };
        vst1q_s32(high.add(i), out);
    }
}
/// # Safety
/// Caller must ensure NEON support and valid element bounds for `line`, `high[i-1..i+4]`, and `low[i..i+4]`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn lifting_update_neon(
    line: *const i32,
    high: *const i32,
    low: *mut i32,
    i: usize,
    inverse: bool,
) {
    use std::arch::aarch64::*;
    // SAFETY: caller validated all input/output pointer ranges and NEON availability.
    unsafe {
        let delta = vshrq_n_s32::<2>(vaddq_s32(
            vaddq_s32(vld1q_s32(high.add(i - 1)), vld1q_s32(high.add(i))),
            vdupq_n_s32(2),
        ));
        let value = if inverse {
            vld1q_s32(line.add(i))
        } else {
            vld2q_s32(line.add(2 * i)).0
        };
        let out = if inverse {
            vsubq_s32(value, delta)
        } else {
            vaddq_s32(value, delta)
        };
        vst1q_s32(low.add(i), out);
    }
}

#[cfg(test)]
mod lifting_tests {
    use super::*;
    #[test]
    fn all_line_sizes_and_negative_coefficients_match_scalar() {
        for n in 2usize..=64 {
            let line: Vec<i32> = (0..n).map(|i| (i as i32 * 137) % 511 - 255).collect();
            let low = n.div_ceil(2);
            let mut a = vec![0; n / 2];
            let mut b = a.clone();
            lifting_predict(&line, &mut a, false, false);
            lifting_predict(&line, &mut b, false, true);
            assert_eq!(a, b);
            let mut aa = vec![0; low];
            let mut bb = aa.clone();
            lifting_update(&line, &a, &mut aa, false, false);
            lifting_update(&line, &b, &mut bb, false, true);
            assert_eq!(aa, bb);
            let mut ev = vec![0; low];
            let mut es = ev.clone();
            lifting_update(&aa, &a, &mut ev, true, false);
            lifting_update(&bb, &b, &mut es, true, true);
            assert_eq!(ev, es);
            lifting_predict(&ev, &mut a, true, false);
            lifting_predict(&es, &mut b, true, true);
            assert_eq!(a, b);
            for i in 0..low {
                assert_eq!(ev[i], line[2 * i]);
            }
            for i in 0..n / 2 {
                assert_eq!(a[i], line[2 * i + 1]);
            }
        }
    }
}

/// Single-pass L1 and L-infinity reduction for static-tile gating.
pub fn differences(a: &[u8], b: &[u8]) -> (u64, u8) {
    assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 checked at runtime and both slices have equal length.
        return unsafe { differences_avx2(a, b) };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: NEON checked at runtime and both slices have equal length.
        return unsafe { differences_neon(a, b) };
    }
    let mut sum = 0;
    let mut maximum = 0;
    for (&x, &y) in a.iter().zip(b) {
        let d = x.abs_diff(y);
        sum += d as u64;
        maximum = maximum.max(d);
    }
    (sum, maximum)
}
/// # Safety
/// Caller must ensure AVX2 is supported and `a.len() == b.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn differences_avx2(a: &[u8], b: &[u8]) -> (u64, u8) {
    use std::arch::x86_64::*;
    // SAFETY: chunk loads stay within `a`/`b` and `lanes` holds 32 writable bytes.
    unsafe {
        let mut m = _mm256_setzero_si256();
        let mut sums = _mm256_setzero_si256();
        let chunks = a.len() / 32;
        for i in 0..chunks {
            let x = _mm256_loadu_si256(a.as_ptr().add(32 * i).cast());
            let y = _mm256_loadu_si256(b.as_ptr().add(32 * i).cast());
            sums = _mm256_add_epi64(sums, _mm256_sad_epu8(x, y));
            m = _mm256_max_epu8(
                m,
                _mm256_or_si256(_mm256_subs_epu8(x, y), _mm256_subs_epu8(y, x)),
            );
        }
        let mut lanes = [0u64; 4];
        _mm256_storeu_si256(lanes.as_mut_ptr().cast(), sums);
        let mut sum = lanes.iter().sum::<u64>();
        let mut max = _mm_max_epu8(_mm256_castsi256_si128(m), _mm256_extracti128_si256::<1>(m));
        max = _mm_max_epu8(max, _mm_srli_si128::<8>(max));
        max = _mm_max_epu8(max, _mm_srli_si128::<4>(max));
        max = _mm_max_epu8(max, _mm_srli_si128::<2>(max));
        max = _mm_max_epu8(max, _mm_srli_si128::<1>(max));
        let mut maximum = _mm_cvtsi128_si32(max) as u8;
        for (&x, &y) in a[chunks * 32..].iter().zip(&b[chunks * 32..]) {
            let d = x.abs_diff(y);
            sum += d as u64;
            maximum = maximum.max(d);
        }
        (sum, maximum)
    }
}
/// # Safety
/// Caller must ensure NEON is supported and `a.len() == b.len()`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn differences_neon(a: &[u8], b: &[u8]) -> (u64, u8) {
    use std::arch::aarch64::*;
    // SAFETY: chunk loads stay within `a`/`b` and NEON is enabled.
    unsafe {
        let mut m = vdupq_n_u8(0);
        let mut sum = 0u64;
        let chunks = a.len() / 16;
        for i in 0..chunks {
            let d = vabdq_u8(
                vld1q_u8(a.as_ptr().add(16 * i)),
                vld1q_u8(b.as_ptr().add(16 * i)),
            );
            m = vmaxq_u8(m, d);
            let s = vpaddlq_u32(vpaddlq_u16(vpaddlq_u8(d)));
            sum += vgetq_lane_u64::<0>(s) + vgetq_lane_u64::<1>(s);
        }
        let mut maximum = vmaxvq_u8(m);
        for (&x, &y) in a[chunks * 16..].iter().zip(&b[chunks * 16..]) {
            let d = x.abs_diff(y);
            sum += d as u64;
            maximum = maximum.max(d);
        }
        (sum, maximum)
    }
}
#[allow(clippy::too_many_arguments)]
pub fn blend_bilinear(
    a0: &[u8],
    a1: &[u8],
    ax: u16,
    ay: u16,
    b0: &[u8],
    b1: &[u8],
    bx: u16,
    by: u16,
    out: &mut [u8],
    scalar_only: bool,
) {
    assert!(
        a0.len() > out.len()
            && a1.len() > out.len()
            && b0.len() > out.len()
            && b1.len() > out.len()
    );
    assert!(ax < 256 && ay < 256 && bx < 256 && by < 256);
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = !scalar_only && std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "aarch64")]
    let use_neon = !scalar_only && std::arch::is_aarch64_feature_detected!("neon");
    let mut i = 0;
    while i < out.len() {
        #[cfg(target_arch = "x86_64")]
        if use_avx2 && i + 16 <= out.len() {
            // SAFETY: AVX2 verified above; input slices exceed `out.len()` so `+1` neighbor loads are valid.
            unsafe {
                let a = bilinear_avx2(a0.as_ptr().add(i), a1.as_ptr().add(i), ax, ay);
                let b = bilinear_avx2(b0.as_ptr().add(i), b1.as_ptr().add(i), bx, by);
                use std::arch::x86_64::*;
                _mm_storeu_si128(out.as_mut_ptr().add(i).cast(), _mm_avg_epu8(a, b));
            }
            i += 16;
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if use_neon && i + 8 <= out.len() {
            // SAFETY: NEON verified above; input slices exceed `out.len()` so `+1` neighbor loads are valid.
            unsafe {
                let a = bilinear_neon(a0.as_ptr().add(i), a1.as_ptr().add(i), ax, ay);
                let b = bilinear_neon(b0.as_ptr().add(i), b1.as_ptr().add(i), bx, by);
                use std::arch::aarch64::*;
                vst1_u8(out.as_mut_ptr().add(i), vrhadd_u8(a, b));
            }
            i += 8;
            continue;
        }
        let interpolate = |r0: &[u8], r1: &[u8], x: u16, y: u16| {
            let top = (r0[i] as u32 * (256 - x as u32) + r0[i + 1] as u32 * x as u32 + 128) >> 8;
            let bot = (r1[i] as u32 * (256 - x as u32) + r1[i + 1] as u32 * x as u32 + 128) >> 8;
            (top * (256 - y as u32) + bot * y as u32 + 128) >> 8
        };
        out[i] = (interpolate(a0, a1, ax, ay) + interpolate(b0, b1, bx, by)).div_ceil(2) as u8;
        i += 1;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = scalar_only;
}
/// # Safety
/// Caller must ensure AVX2 support, `x < 256`, `y < 256`, and 17 readable bytes at `r0` and `r1`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn bilinear_avx2(
    r0: *const u8,
    r1: *const u8,
    x: u16,
    y: u16,
) -> std::arch::x86_64::__m128i {
    use std::arch::x86_64::*;
    // SAFETY: caller guarantees 17 readable bytes per row and AVX2 availability.
    unsafe {
        let mix = |a, b, f: u16| {
            _mm256_srli_epi16::<8>(_mm256_add_epi16(
                _mm256_add_epi16(
                    _mm256_mullo_epi16(a, _mm256_set1_epi16((256 - f) as i16)),
                    _mm256_mullo_epi16(b, _mm256_set1_epi16(f as i16)),
                ),
                _mm256_set1_epi16(128),
            ))
        };
        let load = |p: *const u8| _mm256_cvtepu8_epi16(_mm_loadu_si128(p.cast()));
        let top = mix(load(r0), load(r0.add(1)), x);
        let bottom = mix(load(r1), load(r1.add(1)), x);
        let value = mix(top, bottom, y);
        _mm_packus_epi16(
            _mm256_castsi256_si128(value),
            _mm256_extracti128_si256::<1>(value),
        )
    }
}
/// # Safety
/// Caller must ensure NEON support, `x < 256`, `y < 256`, and 9 readable bytes at `r0` and `r1`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn bilinear_neon(
    r0: *const u8,
    r1: *const u8,
    x: u16,
    y: u16,
) -> std::arch::aarch64::uint8x8_t {
    use std::arch::aarch64::*;
    // SAFETY: caller guarantees 9 readable bytes per row and NEON availability.
    unsafe {
        let mix = |a, b, f: u16| {
            vshrq_n_u16::<8>(vaddq_u16(
                vaddq_u16(vmulq_n_u16(a, 256 - f), vmulq_n_u16(b, f)),
                vdupq_n_u16(128),
            ))
        };
        let load = |p: *const u8| vmovl_u8(vld1_u8(p));
        let top = mix(load(r0), load(r0.add(1)), x);
        let bottom = mix(load(r1), load(r1.add(1)), x);
        vmovn_u16(mix(top, bottom, y))
    }
}

/// Exact `(a + b).div_ceil(2)` blend across equal-length slices.
pub fn avg_u8(a: &[u8], b: &[u8], out: &mut [u8], scalar_only: bool) {
    assert_eq!(a.len(), b.len());
    assert_eq!(a.len(), out.len());
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    if !scalar_only && std::arch::is_x86_feature_detected!("avx2") {
        let chunks = out.len() / 32;
        for c in 0..chunks {
            let o = c * 32;
            // SAFETY: AVX2 checked at runtime and all slices cover o..o+32.
            unsafe {
                avg_avx2(
                    a.as_ptr().add(o),
                    b.as_ptr().add(o),
                    out.as_mut_ptr().add(o),
                );
            }
        }
        i = chunks * 32;
    }
    #[cfg(target_arch = "aarch64")]
    if !scalar_only && std::arch::is_aarch64_feature_detected!("neon") {
        let chunks = out.len() / 16;
        for c in 0..chunks {
            let o = c * 16;
            // SAFETY: NEON checked at runtime and all slices cover o..o+16.
            unsafe {
                avg_neon(
                    a.as_ptr().add(o),
                    b.as_ptr().add(o),
                    out.as_mut_ptr().add(o),
                );
            }
        }
        i = chunks * 16;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = scalar_only;
    while i < out.len() {
        out[i] = ((a[i] as u16 + b[i] as u16 + 1) >> 1) as u8;
        i += 1;
    }
}
/// # Safety
/// Caller must ensure AVX2 support and 32 readable/writable bytes at `a`, `b`, and `out`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn avg_avx2(a: *const u8, b: *const u8, out: *mut u8) {
    use std::arch::x86_64::*;
    // SAFETY: caller guarantees 32 readable/writable bytes and AVX2 support.
    unsafe {
        let x = _mm256_loadu_si256(a.cast());
        let y = _mm256_loadu_si256(b.cast());
        _mm256_storeu_si256(out.cast(), _mm256_avg_epu8(x, y));
    }
}
/// # Safety
/// Caller must ensure NEON support and 16 readable/writable bytes at `a`, `b`, and `out`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn avg_neon(a: *const u8, b: *const u8, out: *mut u8) {
    use std::arch::aarch64::*;
    // SAFETY: caller guarantees 16 readable/writable bytes and NEON support.
    unsafe {
        vst1q_u8(out, vrhaddq_u8(vld1q_u8(a), vld1q_u8(b)));
    }
}

/// Bilinear sampling for a single directional reference frame.
pub fn sample_bilinear_single(
    r0: &[u8],
    r1: &[u8],
    fx: u16,
    fy: u16,
    out: &mut [u8],
    scalar_only: bool,
) {
    assert!(r0.len() > out.len() && r1.len() > out.len());
    assert!(fx < 256 && fy < 256);
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = !scalar_only && std::arch::is_x86_feature_detected!("avx2");
    #[cfg(target_arch = "aarch64")]
    let use_neon = !scalar_only && std::arch::is_aarch64_feature_detected!("neon");
    let mut i = 0;
    while i < out.len() {
        #[cfg(target_arch = "x86_64")]
        if use_avx2 && i + 16 <= out.len() {
            // SAFETY: checked length, AVX2 feature, and +1 horizontal neighbor.
            unsafe {
                let v = bilinear_avx2(r0.as_ptr().add(i), r1.as_ptr().add(i), fx, fy);
                std::arch::x86_64::_mm_storeu_si128(out.as_mut_ptr().add(i).cast(), v);
            }
            i += 16;
            continue;
        }
        #[cfg(target_arch = "aarch64")]
        if use_neon && i + 8 <= out.len() {
            // SAFETY: checked length, NEON feature, and +1 horizontal neighbor.
            unsafe {
                let v = bilinear_neon(r0.as_ptr().add(i), r1.as_ptr().add(i), fx, fy);
                std::arch::aarch64::vst1_u8(out.as_mut_ptr().add(i), v);
            }
            i += 8;
            continue;
        }
        let top = (r0[i] as u32 * (256 - fx as u32) + r0[i + 1] as u32 * fx as u32 + 128) >> 8;
        let bot = (r1[i] as u32 * (256 - fx as u32) + r1[i + 1] as u32 * fx as u32 + 128) >> 8;
        out[i] = ((top * (256 - fy as u32) + bot * fy as u32 + 128) >> 8) as u8;
        i += 1;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = scalar_only;
}

#[cfg(test)]
mod warp_tests {
    use super::*;
    #[test]
    fn bilinear_and_gate_backends_match() {
        for n in [1, 7, 16, 32, 63] {
            let a: Vec<u8> = (0..n + 1).map(|i| (i * 173 % 256) as u8).collect();
            let b: Vec<u8> = (0..n + 1).map(|i| ((i * 73 + 137) % 256) as u8).collect();
            let mut avg_s = vec![0; n];
            let mut avg_r = vec![0; n];
            avg_u8(&a[..n], &b[..n], &mut avg_s, false);
            avg_u8(&a[..n], &b[..n], &mut avg_r, true);
            assert_eq!(avg_s, avg_r);
            for frac in [0, 1, 64, 128, 255] {
                let mut single_s = vec![0; n];
                let mut single_r = vec![0; n];
                sample_bilinear_single(&a, &b, frac, 255 - frac, &mut single_s, false);
                sample_bilinear_single(&a, &b, frac, 255 - frac, &mut single_r, true);
                assert_eq!(single_s, single_r);
                let mut simd = vec![0; n];
                let mut scalar = simd.clone();
                blend_bilinear(
                    &a,
                    &b,
                    frac,
                    255 - frac,
                    &b,
                    &a,
                    frac,
                    frac,
                    &mut simd,
                    false,
                );
                blend_bilinear(
                    &a,
                    &b,
                    frac,
                    255 - frac,
                    &b,
                    &a,
                    frac,
                    frac,
                    &mut scalar,
                    true,
                );
                assert_eq!(simd, scalar);
            }
            let expected = a
                .iter()
                .zip(&b)
                .map(|(&x, &y)| x.abs_diff(y))
                .max()
                .unwrap();
            assert_eq!(differences(&a, &b), (scalar(&a, &b), expected));
        }
    }
}

#[cfg(test)]
mod cubic_tests {
    use super::*;
    #[test]
    fn quarters_dispatch_equals_scalar_at_edges_and_tails() {
        for width in [2, 7, 32, 64, 130] {
            let src: Vec<_> = (0..width)
                .map(|i| ((i * 179 + i / 7) % 256) as u8)
                .collect();
            for x in 0..width {
                let n = (width - x).min(64);
                let mut a = vec![0; n];
                let mut b = a.clone();
                let mut aa = a.clone();
                let mut bb = a.clone();
                cubic_quarters(&src, x, &mut a, &mut b, false);
                cubic_quarters(&src, x, &mut aa, &mut bb, true);
                assert_eq!(a, aa);
                assert_eq!(b, bb);
            }
        }
    }
}
