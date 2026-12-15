//! Sum of absolute differences of two luma planes: the scene score of `select` and `scdet`.
//! The sum is exact integer arithmetic, so every path (AVX2, NEON, scalar) gives the same
//! value. It runs on the calling thread: split over rayon's threads beside the decoders, a 4K
//! plane cost more wall time than it saved (the bands took the decoders' cores).

/// Σ |a[i] - b[i]| over the common length of `a` and `b`.
pub fn sad(a: &[u8], b: &[u8]) -> u64 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    // SAFETY: AVX2 is checked first; the kernels read only within `a` and `b`.
    #[cfg(target_arch = "x86_64")]
    let (sum, done) = if avx2() { unsafe { sad_avx2(a, b) } } else { (0, 0) };
    // SAFETY: NEON is part of the AArch64 baseline; the kernel reads only within `a` and `b`.
    #[cfg(target_arch = "aarch64")]
    let (sum, done) = unsafe { sad_neon(a, b) };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let (sum, done) = (0u64, 0usize);
    sum + scalar(&a[done..], &b[done..])
}

/// Σ |a[i] - b[i]| of 16-bit samples (high bit depth luma) over their common length.
pub fn sad16(a: &[u16], b: &[u16]) -> u64 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    // SAFETY: AVX2 is checked first; the kernels read only within `a` and `b`.
    #[cfg(target_arch = "x86_64")]
    let (sum, done) = if avx2() { unsafe { sad16_avx2(a, b) } } else { (0, 0) };
    // SAFETY: NEON is part of the AArch64 baseline; the kernel reads only within `a` and `b`.
    #[cfg(target_arch = "aarch64")]
    let (sum, done) = unsafe { sad16_neon(a, b) };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let (sum, done) = (0u64, 0usize);
    sum + a[done..].iter().zip(&b[done..]).map(|(x, y)| x.abs_diff(*y) as u64).sum::<u64>()
}

/// 32 samples per step: |a - b| as max - min in 16-bit lanes, widened to 32-bit lanes (zero
/// extension, so any 16-bit sample works), summed into 64-bit lanes every 1024 steps.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sad16_avx2(a: &[u16], b: &[u16]) -> (u64, usize) {
    use std::arch::x86_64::*;
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let zero = _mm256_setzero_si256();
    let mut wide = _mm256_setzero_si256();
    let mut i = 0;
    while i + 32 <= n {
        let mut acc = _mm256_setzero_si256();
        // At most 1024 steps of 4 * 65535 per 32-bit lane: below 2^32.
        let end = (i + 32 * 1024).min(n - n % 32);
        while i < end {
            let a0 = _mm256_loadu_si256(pa.add(i) as *const __m256i);
            let b0 = _mm256_loadu_si256(pb.add(i) as *const __m256i);
            let a1 = _mm256_loadu_si256(pa.add(i + 16) as *const __m256i);
            let b1 = _mm256_loadu_si256(pb.add(i + 16) as *const __m256i);
            let d0 = _mm256_sub_epi16(_mm256_max_epu16(a0, b0), _mm256_min_epu16(a0, b0));
            let d1 = _mm256_sub_epi16(_mm256_max_epu16(a1, b1), _mm256_min_epu16(a1, b1));
            acc = _mm256_add_epi32(acc, _mm256_unpacklo_epi16(d0, zero));
            acc = _mm256_add_epi32(acc, _mm256_unpackhi_epi16(d0, zero));
            acc = _mm256_add_epi32(acc, _mm256_unpacklo_epi16(d1, zero));
            acc = _mm256_add_epi32(acc, _mm256_unpackhi_epi16(d1, zero));
            i += 32;
        }
        wide = _mm256_add_epi64(wide, _mm256_unpacklo_epi32(acc, zero));
        wide = _mm256_add_epi64(wide, _mm256_unpackhi_epi32(acc, zero));
    }
    let mut lanes = [0u64; 4];
    _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, wide);
    (lanes.iter().sum(), i)
}

/// 16 samples per step: absolute differences pairwise added into 32-bit lanes, folded into
/// 64-bit lanes every step.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn sad16_neon(a: &[u16], b: &[u16]) -> (u64, usize) {
    use std::arch::aarch64::*;
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut acc = vdupq_n_u64(0);
    let mut i = 0;
    while i + 16 <= n {
        let d0 = vabdq_u16(vld1q_u16(pa.add(i)), vld1q_u16(pb.add(i)));
        let d1 = vabdq_u16(vld1q_u16(pa.add(i + 8)), vld1q_u16(pb.add(i + 8)));
        let s = vpadalq_u16(vpaddlq_u16(d0), d1);
        acc = vpadalq_u32(acc, s);
        i += 16;
    }
    (vaddvq_u64(acc), i)
}

fn scalar(a: &[u8], b: &[u8]) -> u64 {
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum()
}

#[cfg(target_arch = "x86_64")]
fn avx2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::is_x86_feature_detected!("avx2"))
}

/// 128 bytes per step with `vpsadbw` (four 64-bit partial sums per register); returns the sum
/// and how many bytes it covered.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sad_avx2(a: &[u8], b: &[u8]) -> (u64, usize) {
    use std::arch::x86_64::*;
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut acc0 = _mm256_setzero_si256();
    let mut acc1 = _mm256_setzero_si256();
    let mut acc2 = _mm256_setzero_si256();
    let mut acc3 = _mm256_setzero_si256();
    let mut i = 0;
    while i + 128 <= n {
        let a0 = _mm256_loadu_si256(pa.add(i) as *const __m256i);
        let b0 = _mm256_loadu_si256(pb.add(i) as *const __m256i);
        let a1 = _mm256_loadu_si256(pa.add(i + 32) as *const __m256i);
        let b1 = _mm256_loadu_si256(pb.add(i + 32) as *const __m256i);
        let a2 = _mm256_loadu_si256(pa.add(i + 64) as *const __m256i);
        let b2 = _mm256_loadu_si256(pb.add(i + 64) as *const __m256i);
        let a3 = _mm256_loadu_si256(pa.add(i + 96) as *const __m256i);
        let b3 = _mm256_loadu_si256(pb.add(i + 96) as *const __m256i);
        acc0 = _mm256_add_epi64(acc0, _mm256_sad_epu8(a0, b0));
        acc1 = _mm256_add_epi64(acc1, _mm256_sad_epu8(a1, b1));
        acc2 = _mm256_add_epi64(acc2, _mm256_sad_epu8(a2, b2));
        acc3 = _mm256_add_epi64(acc3, _mm256_sad_epu8(a3, b3));
        i += 128;
    }
    while i + 32 <= n {
        let a0 = _mm256_loadu_si256(pa.add(i) as *const __m256i);
        let b0 = _mm256_loadu_si256(pb.add(i) as *const __m256i);
        acc0 = _mm256_add_epi64(acc0, _mm256_sad_epu8(a0, b0));
        i += 32;
    }
    let acc = _mm256_add_epi64(_mm256_add_epi64(acc0, acc1), _mm256_add_epi64(acc2, acc3));
    let mut lanes = [0u64; 4];
    _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc);
    (lanes.iter().sum(), i)
}

/// 64 bytes per step: absolute differences widened into 16-bit lanes, folded into 32-bit
/// lanes every step (no overflow), summed at the end.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn sad_neon(a: &[u8], b: &[u8]) -> (u64, usize) {
    use std::arch::aarch64::*;
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut acc = vdupq_n_u32(0);
    let mut sum = 0u64;
    let mut i = 0;
    let mut steps = 0u32;
    while i + 64 <= n {
        let mut s16 = vabdl_u8(vld1_u8(pa.add(i)), vld1_u8(pb.add(i)));
        s16 = vabal_high_u8(s16, vld1q_u8(pa.add(i)), vld1q_u8(pb.add(i)));
        let mut t16 = vabdl_u8(vld1_u8(pa.add(i + 16)), vld1_u8(pb.add(i + 16)));
        t16 = vabal_high_u8(t16, vld1q_u8(pa.add(i + 16)), vld1q_u8(pb.add(i + 16)));
        s16 = vabal_u8(s16, vld1_u8(pa.add(i + 32)), vld1_u8(pb.add(i + 32)));
        s16 = vabal_high_u8(s16, vld1q_u8(pa.add(i + 32)), vld1q_u8(pb.add(i + 32)));
        t16 = vabal_u8(t16, vld1_u8(pa.add(i + 48)), vld1_u8(pb.add(i + 48)));
        t16 = vabal_high_u8(t16, vld1q_u8(pa.add(i + 48)), vld1q_u8(pb.add(i + 48)));
        // Each 16-bit lane holds at most 4 * 255: fold into 32 bits now.
        acc = vpadalq_u16(acc, s16);
        acc = vpadalq_u16(acc, t16);
        i += 64;
        steps += 1;
        // A 32-bit lane gains at most 4 * 1020 per step: drain well before it could overflow.
        if steps == 1 << 18 {
            sum += vaddlvq_u32(acc);
            acc = vdupq_n_u32(0);
            steps = 0;
        }
    }
    (sum + vaddlvq_u32(acc), i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn every_path_matches_scalar() {
        for n in [0, 1, 31, 32, 33, 127, 128, 129, 1000, 4096 + 77, 3 << 20] {
            let (a, b) = (noise(n, 1), noise(n, 2));
            let want = scalar(&a, &b);
            assert_eq!(sad(&a, &b), want, "n={n}");
        }
    }

    #[test]
    fn sixteen_bit_matches_scalar() {
        for n in [0, 1, 15, 16, 31, 32, 33, 4095, 4096, 4097, 100_003, 32 * 1024 + 5, 32 * 1024 * 3 + 40] {
            let (a, b): (Vec<u16>, Vec<u16>) = (
                noise(2 * n, 3).chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
                noise(2 * n, 4).chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
            );
            let want: u64 = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y) as u64).sum();
            assert_eq!(sad16(&a, &b), want, "n={n}");
        }
        let n = 3840 * 2160;
        assert_eq!(sad16(&vec![0; n], &vec![u16::MAX; n]), u16::MAX as u64 * n as u64);
    }

    #[test]
    fn extremes_do_not_overflow() {
        // 0 against 255 everywhere: the largest difference in every lane, over a 4K plane.
        let n = 3840 * 2160 + 7;
        let (a, b) = (vec![0u8; n], vec![255u8; n]);
        assert_eq!(sad(&a, &b), 255 * n as u64);
        assert_eq!(sad(&b, &a), 255 * n as u64);
    }
}
