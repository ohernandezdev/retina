//! Fixed-point sine and cosine for the `rotate` filter.
//!
//! Checked against measured `rotate` values. Uses the Maclaurin series
//! of sine up to the x⁹ term, evaluated in 2^-20 fixed point with divisions truncated
//! toward zero, then rounded to 2^-16.

/// π in units of 2^-20 rad, rounded to nearest: 3 294 199.
pub const PI_Q20: i64 = 3_294_199;

const PI: i128 = PI_Q20 as i128;
const HALF_PI: i128 = PI / 2;
const ONE: i128 = 1 << 20;

/// Sine of `angle` (units of 2^-20 rad) in units of 2^-16.
pub fn sin_q16(angle: i64) -> i64 {
    // i128 keeps `PI - angle` and the reduction exact over the whole i64 range.
    let mut x = i128::from(angle);
    if x < 0 {
        // sin(-a) = sin(π + a); written with the fixed-point π.
        x = PI - x;
    }
    x %= 2 * PI;
    if x > PI {
        x -= 2 * PI;
    }
    // Fold into [-π/2, π/2] with sin(x) = sin(±π - x).
    if x > HALF_PI {
        x = PI - x;
    } else if x < -HALF_PI {
        x = -PI - x;
    }
    // Rust's `/` on integers truncates toward zero, as the series needs.
    let x2 = x * x / ONE;
    let mut term = x;
    let mut sum = x;
    for k in [2i128, 4, 6, 8] {
        term = term * x2 / ONE / -(k * (k + 1));
        sum += term;
    }
    // 2^-20 to 2^-16, rounding halves up.
    ((sum + 8) >> 4) as i64
}

/// Cosine of `angle` (units of 2^-20 rad) in units of 2^-16.
pub fn cos_q16(angle: i64) -> i64 {
    sin_q16(angle.saturating_add(PI_Q20 / 2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// sha256 of `tests/fixtures/filters/sine-table.csv` (header and every row), so the full check
    /// runs even where the data directory is absent.
    const TABLE_SHA256: &str = "ac810edee547a3f9a217a667afa15450a31fb5ca5903d09ca5ce9a796c37a4bd";

    /// The angles of the measured table, in ascending order without
    /// duplicates (the file's order). Rendering them with `sin_q16` must reproduce the
    /// file byte for byte.
    fn table_angles() -> Vec<i64> {
        let mut v: Vec<i64> = Vec::new();
        let p = PI_Q20;
        let mut a = -3 * p;
        while a <= 3 * p {
            v.push(a);
            a += 1009;
        }
        let h = p / 2;
        for m in -12i64..=12 {
            // Multiples of π/2 with the division truncated toward zero.
            let c = m * p / 2;
            for d in -40..=40 {
                v.push(c + d);
            }
        }
        for deg in -720i64..=720 {
            let t = (deg as f64).to_radians() * f64::from(1u32 << 20);
            let base = t.trunc() as i64;
            v.push(base);
            v.push(base + h);
        }
        v.extend_from_slice(&[0, 1, -1, 1 << 20, -(1 << 20), (1 << 31) - 1, -(1 << 31)]);
        v.extend_from_slice(&[1 << 40, -(1 << 40)]);
        v.sort_unstable();
        v.dedup();
        v
    }

    fn render(angles: &[i64]) -> String {
        let mut s = String::from("angle_q20,sine_q16\n");
        for &a in angles {
            s.push_str(&format!("{a},{}\n", sin_q16(a)));
        }
        s
    }

    #[test]
    fn exact_points() {
        assert_eq!(sin_q16(0), 0);
        assert_eq!(sin_q16(PI_Q20 / 2), 65536);
        assert_eq!(cos_q16(0), 65536);
        // No overflow at the extremes of i64.
        let _ = sin_q16(i64::MIN);
        let _ = sin_q16(i64::MAX);
        let _ = cos_q16(i64::MAX);
    }

    #[test]
    fn regenerated_table_matches_digest() {
        let text = render(&table_angles());
        let got = format!("{:x}", Sha256::digest(text.as_bytes()));
        assert_eq!(got, TABLE_SHA256);
    }

    /// Row-by-row check against the measured table (tests/fixtures/filters/sine-table.csv).
    #[test]
    fn every_row_of_data_file() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/filters");
        // A Windows checkout may have CRLF line ends; the digest is of the LF text.
        let text = std::fs::read_to_string(dir.join("sine-table.csv")).expect("sine-table.csv").replace("\r\n", "\n");
        let mut rows = 0;
        for line in text.lines().skip(1) {
            let (a, s) = line.split_once(',').expect("two columns");
            let a: i64 = a.parse().unwrap();
            let s: i64 = s.parse().unwrap();
            assert_eq!(sin_q16(a), s, "angle {a}");
            assert_eq!(cos_q16(a - PI_Q20 / 2), s, "cos at angle {a} - PI/2");
            rows += 1;
        }
        assert_eq!(rows, 23_595);
        let got = format!("{:x}", Sha256::digest(text.as_bytes()));
        assert_eq!(got, TABLE_SHA256);
    }
}
