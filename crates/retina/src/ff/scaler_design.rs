//! Integer resampling filters and the 9 to 12-bit rounding table of the byte-exact scaler.
//!
//! Tests check a reference coefficient digest and dither offsets measured with `ffmpeg`.
//! The kernels are the published ones (cubic
//! convolution with a = −0.6, the triangle, Lanczos-3, box overlap and nearest neighbour);
//! the fixed-point geometry, trimming and rounding are checked against reference tables.

use crate::ff::scaler_cr::Algo;

/// One direction of one plane: `dst` output samples from `src` input samples.
pub struct Design {
    /// Taps per output sample (N).
    pub taps: usize,
    /// For each output sample, the index of the input sample its first tap reads.
    pub first: Vec<usize>,
    /// `taps` signed coefficients per output sample, output sample by output sample.
    pub coef: Vec<i16>,
}

/// Horizontal filters: coefficients sum to 2^14 and N is a multiple of 4.
/// Vertical filters: coefficients sum to 2^12 and N is a multiple of 2, or N = 1.
pub enum Dir {
    Horizontal,
    Vertical,
}

/// Distances are in units of 2^-30 samples.
const D_ONE: i128 = 1 << 30;
/// Coordinates are in units of 2^-17 input samples (twice the 16.16 resolution).
const C_ONE: i128 = 1 << 17;
/// Largest N in scope.
const MAX_TAPS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kernel {
    Bicubic,
    Bilinear,
    Lanczos,
    Area,
    Point,
}

impl Kernel {
    fn of(algo: Algo) -> Kernel {
        match algo {
            Algo::Bicubic => Kernel::Bicubic,
            Algo::Bilinear => Kernel::Bilinear,
            Algo::Lanczos => Kernel::Lanczos,
            Algo::Area => Kernel::Area,
            Algo::Point => Kernel::Point,
        }
    }

    /// Extra taps beyond the first one in the upscaling window (the support × 2).
    fn reach(self) -> i128 {
        match self {
            Kernel::Bicubic => 4,
            Kernel::Bilinear => 2,
            Kernel::Lanczos => 6,
            Kernel::Area => 1,
            Kernel::Point => 0,
        }
    }
}

/// Truncating division (toward zero), which is Rust's `/` on integers.
fn div_trunc(a: i128, b: i128) -> i128 {
    a / b
}

/// a / b rounded to nearest with halves away from zero, for b > 0.
fn div_round_away(a: i128, b: i128) -> i128 {
    let q = (2 * a.abs() + b) / (2 * b);
    if a < 0 {
        -q
    } else {
        q
    }
}

/// Keys' cubic convolution (Mitchell–Netravali B = 0, C = 0.6) in exact integers:
/// 6·k(x)·2^54 for the distance `d` in 2^-30 units, divided by 2^m.
fn bicubic_weight(d: i128, m: u32) -> i128 {
    if d >= 2 * D_ONE {
        return 0;
    }
    // C = 0.6 in 2^-24 units, rounded down; B = 0.
    const C: i128 = 10_066_329;
    const ONE24: i128 = 1 << 24;
    let d2 = (d * d) >> 30;
    let d3 = (d2 * d) >> 30;
    let v = if d < D_ONE {
        // (12 − 9B − 6C)x³ + (−18 + 12B + 6C)x² + (6 − 2B)
        (12 * ONE24 - 6 * C) * d3 + (-18 * ONE24 + 6 * C) * d2 + (6 * ONE24) * D_ONE
    } else {
        // (−B − 6C)x³ + (6B + 30C)x² + (−12B − 48C)x + (8B + 24C)
        (-6 * C) * d3 + (30 * C) * d2 + (-48 * C) * d + (24 * C) * D_ONE
    };
    div_trunc(v, 1 << m)
}

/// Lanczos-3, sinc(x)·sinc(x/3), in double precision times `u`, truncated.
fn lanczos_weight(d: i128, u: i128) -> i128 {
    if d == 0 {
        return u;
    }
    let x = d as f64 / D_ONE as f64;
    if x > 3.0 {
        return 0;
    }
    let px = std::f64::consts::PI * x;
    let v = px.sin() * (px / 3.0).sin() * 3.0 / (px * px);
    (v * u as f64) as i128
}

/// One output sample's raw window: the input index of its first tap, and its weights.
struct Window {
    start: i128,
    weights: Vec<i128>,
}

/// The filter, or None when it is out of scope (256 taps or more, or a zero size).
pub fn design(src: usize, dst: usize, algo: Algo, dir: Dir) -> Option<Design> {
    if src == 0 || dst == 0 {
        return None;
    }
    let kernel = Kernel::of(algo);
    let (target, align): (i128, usize) = match dir {
        Dir::Horizontal => (1 << 14, 4),
        Dir::Vertical => (1 << 12, 2),
    };
    let s = src as i128;
    let n_out = dst as i128;
    // 16.16 step, halves rounded up.
    let step = (65536 * s + n_out / 2) / n_out;
    let m = if src >= 2 * dst { (src / dst).ilog2().min(8) } else { 0 };
    let u: i128 = 1 << (54 - m);
    let upscaling = step <= 65536;

    let windows = raw_windows(kernel, s, n_out, step, u, m, upscaling);
    let windows_len = windows.len();

    // Trimmed tails: taps whose running |weight| total from an end stays at or below
    // 0.002·U. The weights near the threshold are below 2^53, so the comparison in f64 is
    // exact; it is done on the floor of the threshold in integers.
    let limit = (0.002 * u as f64).floor() as i128;
    let mut lead = Vec::with_capacity(windows_len);
    let mut trail = Vec::with_capacity(windows_len);
    for w in &windows {
        let len = w.weights.len();
        let mut total = 0;
        let mut l = 0;
        while l + 1 < len {
            total += w.weights[l].abs();
            if total > limit {
                break;
            }
            l += 1;
        }
        let mut total = 0;
        let mut r = 0;
        while r + 1 < len - l {
            total += w.weights[len - 1 - r].abs();
            if total > limit {
                break;
            }
            r += 1;
        }
        lead.push(l);
        trail.push(r);
    }

    // Move each first index past its leading tail, but never past the next sample's.
    let mut firsts = vec![0i128; windows_len];
    for i in (0..windows_len).rev() {
        let start = windows[i].start;
        let mut f = start + lead[i] as i128;
        if i + 1 < windows_len && f > firsts[i + 1] {
            f = start.max(firsts[i + 1]);
        }
        firsts[i] = f;
    }

    let mut taps = 1;
    for (i, w) in windows.iter().enumerate() {
        let skipped = (firsts[i] - w.start) as usize;
        taps = taps.max(w.weights.len() - skipped - trail[i]);
    }
    if !(matches!(dir, Dir::Vertical) && taps == 1) {
        taps = taps.div_ceil(align) * align;
    }
    // Out of scope from 256 taps on, counted after alignment (the data cannot tell this
    // apart from counting before it; the stricter reading never hands the passes 256 taps).
    if taps >= MAX_TAPS {
        return None;
    }

    let mut first = Vec::with_capacity(dst);
    let mut coef = Vec::with_capacity(dst * taps);
    let mut kept = vec![0i128; taps];
    let last = s - 1;
    for (i, w) in windows.iter().enumerate() {
        let f = firsts[i];
        // Keep `taps` taps from f, inside the input: weight before the first input sample
        // goes to the first, weight past the last goes to the last.
        let placed = if taps as i128 <= s { f.clamp(0, s - taps as i128) } else { 0 };
        kept.fill(0);
        for t in 0..taps as i128 {
            let j = f + t - w.start;
            if j < 0 || j >= w.weights.len() as i128 {
                continue;
            }
            let at = (f + t).clamp(0, last) - placed;
            kept[at as usize] += w.weights[j as usize];
        }
        // Normalise with the rounding error carried from tap to tap.
        let total: i128 = kept.iter().sum();
        let mut scale = (total + target / 2).div_euclid(target);
        if scale == 0 {
            scale = 1;
        }
        let mut running = 0;
        let mut prev = 0;
        for &v in kept.iter() {
            running += v;
            let r = div_round_away(running, scale);
            coef.push(i16::try_from(r - prev).ok()?);
            prev = r;
        }
        first.push(placed as usize);
    }
    Some(Design { taps, first, coef })
}

/// Raw weights of every output sample, before trimming and the edge rule.
fn raw_windows(kernel: Kernel, s: i128, n_out: i128, step: i128, u: i128, m: u32, upscaling: bool) -> Vec<Window> {
    let mut out = Vec::with_capacity(n_out as usize);
    // No scaling: one tap of full weight on the same index.
    if (step - 65536).abs() < 10 {
        for i in 0..n_out {
            out.push(Window { start: i, weights: vec![u] });
        }
        return out;
    }
    if kernel == Kernel::Point || (kernel == Kernel::Area && upscaling) {
        for i in 0..n_out {
            // 16.16 coordinate of the output sample's centre.
            let p = (step / 2 - 32768) + i * step;
            if kernel == Kernel::Point {
                out.push(Window { start: (p + 32768) >> 16, weights: vec![u] });
            } else {
                // Linear interpolation between the two nearest input samples.
                let j = p >> 16;
                let unit = u >> 16;
                let weights = (j..=j + 1).map(|jj| (u - (jj * 65536 - p).abs() * unit).max(0)).collect();
                out.push(Window { start: j, weights });
            }
        }
        return out;
    }

    let reach = kernel.reach();
    let n = if upscaling { 1 + reach } else { 1 + (reach * s + n_out - 1) / n_out };
    let n = n.min(s - 2).max(1);
    let bilinear_unit = u >> 30;
    let area_unit = u >> 46;
    for i in 0..n_out {
        // 2^17 times the input coordinate of the output sample's centre.
        let centre = (2 * i + 1) * step - 65536;
        let start = div_trunc(centre - (n - 2) * 65536, C_ONE);
        let mut weights = Vec::with_capacity(n as usize);
        for j in 0..n {
            let mut d = ((start + j) * C_ONE - centre).abs() << 13;
            if !upscaling {
                d = d * n_out / s;
            }
            let w = match kernel {
                Kernel::Bilinear => {
                    if d < D_ONE {
                        (D_ONE - d) * bilinear_unit
                    } else {
                        0
                    }
                }
                Kernel::Lanczos => lanczos_weight(d, u),
                Kernel::Bicubic => bicubic_weight(d, m),
                Kernel::Area => {
                    let e = (d - (1 << 29)) * step;
                    let v = if e < -(1 << 45) {
                        1 << 46
                    } else if e < 1 << 45 {
                        (1 << 45) - e
                    } else {
                        0
                    };
                    v * area_unit
                }
                Kernel::Point => unreachable!("point uses its own window"),
            };
            weights.push(w);
        }
        out.push(Window { start, weights });
    }
    out
}

/// Measured 9 to 12-bit rounding offsets for Y and U, at [y mod 8][x mod 8].
const DEEP_OFFSETS: [[u8; 8]; 8] = [
    [36, 68, 60, 92, 34, 66, 58, 90],
    [100, 4, 124, 28, 98, 2, 122, 26],
    [52, 84, 44, 76, 50, 82, 42, 74],
    [116, 20, 108, 12, 114, 18, 106, 10],
    [32, 64, 56, 88, 38, 70, 62, 94],
    [96, 0, 120, 24, 102, 6, 126, 30],
    [48, 80, 40, 72, 54, 86, 46, 78],
    [112, 16, 104, 8, 118, 22, 110, 14],
];

/// Rounding offset (0..=126) the vertical pass adds, in intermediate units, at output
/// column x and row y of a plane, when the source has 9 to 12 bits.
/// plane: 0 = Y, 1 = U, 2 = V.
pub fn deep_offset(plane: usize, x: usize, y: usize) -> u8 {
    // V reads the same rows with the columns moved by 3.
    let shift = if plane == 2 { 3 } else { 0 };
    DEEP_OFFSETS[y % 8][(x + shift) % 8]
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    /// sha256 of every reference coefficient table, written as
    /// `src,dst,kernel,dir,taps;first…;coef…` (or `…,none`) lines sorted by src, dst,
    /// kernel (bicubic, bilinear, lanczos, area, neighbor) and dir.
    const TABLES_SHA256: &str = "98c62bfa94b8f1c9ec28b08d7c1295656979618ecafedcac73e9ee989ed09527";

    const KERNELS: [(&str, Algo); 5] =
        [("bicubic", Algo::Bicubic), ("bilinear", Algo::Bilinear), ("lanczos", Algo::Lanczos), ("area", Algo::Area), ("neighbor", Algo::Point)];

    const NAMED: [usize; 20] = [3840, 2160, 1920, 1080, 1280, 720, 641, 640, 361, 360, 321, 320, 181, 180, 161, 160, 100, 91, 90, 45];

    fn dir_of(name: &str) -> Dir {
        if name == "h" {
            Dir::Horizontal
        } else {
            Dir::Vertical
        }
    }

    fn line(src: usize, dst: usize, kernel: &str, dir: &str, d: Option<&Design>) -> String {
        let mut s = format!("{src},{dst},{kernel},{dir},");
        match d {
            None => s.push_str("none"),
            Some(d) => {
                let first: Vec<String> = d.first.iter().map(|v| v.to_string()).collect();
                let coef: Vec<String> = d.coef.iter().map(|v| v.to_string()).collect();
                let _ = write!(s, "{};{};{}", d.taps, first.join(" "), coef.join(" "));
            }
        }
        s.push('\n');
        s
    }

    fn algo_of(name: &str) -> Algo {
        KERNELS.iter().find(|(n, _)| *n == name).expect("kernel").1
    }

    #[test]
    fn all_tables_match_digest() {
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for s in 1..=40 {
            for d in 1..=40 {
                pairs.push((s, d));
            }
        }
        for &s in &NAMED {
            for &d in &NAMED {
                pairs.push((s, d));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        assert_eq!(pairs.len(), 2000);
        let mut text = String::new();
        for (src, dst) in pairs {
            for (name, _) in KERNELS {
                for dir in ["h", "v"] {
                    let d = design(src, dst, algo_of(name), dir_of(dir));
                    text.push_str(&line(src, dst, name, dir, d.as_ref()));
                }
            }
        }
        let got = format!("{:x}", Sha256::digest(text.as_bytes()));
        assert_eq!(got, TABLES_SHA256);
    }

    #[test]
    fn properties_on_other_sizes() {
        // Sizes outside the data: sums, order and bounds of every table.
        let sizes = [1usize, 2, 3, 7, 13, 99, 257, 480, 853, 1366, 2560, 4096];
        for &src in &sizes {
            for &dst in &sizes {
                for (_, algo) in KERNELS {
                    for (dir, sum) in [(Dir::Horizontal, 1 << 14), (Dir::Vertical, 1 << 12)] {
                        let h = matches!(dir, Dir::Horizontal);
                        let Some(d) = design(src, dst, algo, dir) else {
                            continue;
                        };
                        assert!(d.taps < 256);
                        assert!(d.taps % if h { 4 } else { 2 } == 0 || (!h && d.taps == 1));
                        assert_eq!(d.first.len(), dst);
                        assert_eq!(d.coef.len(), dst * d.taps);
                        for (i, row) in d.coef.chunks(d.taps).enumerate() {
                            let total: i32 = row.iter().map(|&c| i32::from(c)).sum();
                            assert_eq!(total, sum, "{src}->{dst} row {i}");
                            if d.taps <= src {
                                assert!(d.first[i] + d.taps <= src);
                            }
                            if i > 0 {
                                assert!(d.first[i] >= d.first[i - 1]);
                            }
                        }
                    }
                }
            }
        }
        assert!(design(0, 4, Algo::Bicubic, Dir::Horizontal).is_none());
        assert!(design(4, 0, Algo::Bicubic, Dir::Vertical).is_none());
    }

    const Y_TABLE: [[u8; 8]; 8] = [
        [36, 68, 60, 92, 34, 66, 58, 90],
        [100, 4, 124, 28, 98, 2, 122, 26],
        [52, 84, 44, 76, 50, 82, 42, 74],
        [116, 20, 108, 12, 114, 18, 106, 10],
        [32, 64, 56, 88, 38, 70, 62, 94],
        [96, 0, 120, 24, 102, 6, 126, 30],
        [48, 80, 40, 72, 54, 86, 46, 78],
        [112, 16, 104, 8, 118, 22, 110, 14],
    ];

    const V_TABLE: [[u8; 8]; 8] = [
        [92, 34, 66, 58, 90, 36, 68, 60],
        [28, 98, 2, 122, 26, 100, 4, 124],
        [76, 50, 82, 42, 74, 52, 84, 44],
        [12, 114, 18, 106, 10, 116, 20, 108],
        [88, 38, 70, 62, 94, 32, 64, 56],
        [24, 102, 6, 126, 30, 96, 0, 120],
        [72, 54, 86, 46, 78, 48, 80, 40],
        [8, 118, 22, 110, 14, 112, 16, 104],
    ];

    #[test]
    fn deep_offsets_match_reference_tables() {
        for (plane, table) in [(0, &Y_TABLE), (1, &Y_TABLE), (2, &V_TABLE)] {
            for y in 0..8 {
                for x in 0..8 {
                    assert_eq!(deep_offset(plane, x, y), table[y][x], "plane {plane} {x},{y}");
                    // Period 8 in both directions.
                    assert_eq!(deep_offset(plane, x + 8 * 37, y + 8 * 5), table[y][x]);
                }
            }
        }
        // Halved, the Y table is a permutation of 0..63.
        let mut seen = [false; 64];
        for row in &Y_TABLE {
            for &v in row {
                assert_eq!(v % 2, 0);
                assert!(!seen[usize::from(v / 2)]);
                seen[usize::from(v / 2)] = true;
            }
        }
    }

    /// The measured files (tests/fixtures/filters) agree with the tables.
    #[test]
    fn deep_offsets_match_measured_files() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/filters");
        for name in ["deep-offsets-measured-m8.txt", "deep-offsets-measured-m100.txt"] {
            let text = std::fs::read_to_string(dir.join(name)).expect("measured file");
            let mut plane = 0;
            let mut y = 0;
            for l in text.lines() {
                let l = l.trim();
                if let Some(rest) = l.strip_prefix('[') {
                    let vals: Vec<u8> = rest.trim_end_matches(']').split(',').map(|v| v.trim().parse().unwrap()).collect();
                    for (x, &v) in vals.iter().enumerate() {
                        assert_eq!(deep_offset(plane, x, y), v, "{name} plane {plane}");
                    }
                    y += 1;
                    if y == 8 {
                        y = 0;
                        plane += 1;
                    }
                } else {
                    assert!(l.contains("periodic True"), "{name}: {l}");
                }
            }
            assert_eq!(plane, 3);
        }
    }
}
