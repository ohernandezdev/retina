//! Fade curves shared by afade and acrossfade.
//!
//! Curve names and values follow `ffmpeg -h filter=afade`; gains were checked against
//! the binary. The shapes are textbook functions: sines and
//! their inverses, powers and roots, a logistic sigmoid and the normalised sinc.

use anyhow::{bail, Result};
use std::f64::consts::{FRAC_1_PI, FRAC_2_PI, FRAC_PI_2, FRAC_PI_4, PI};

// The C library's cube root, which FFmpeg's numbers come from. Rust's own `f64::cbrt` (which
// also takes the plain `cbrt` symbol at link time) is correctly rounded where glibc's is not
// always: glibc gives cbrt(0.015625) = 0.24999999999999997. glibc 2.27+ also exports it as
// `cbrtf64`, a name nothing else defines.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    #[link_name = "cbrtf64"]
    fn libc_cbrt(x: f64) -> f64;
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn c_cbrt(x: f64) -> f64 {
    // SAFETY: a pure C math function of one double.
    unsafe { libc_cbrt(x) }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn c_cbrt(x: f64) -> f64 {
    x.cbrt()
}

/// A fade shape: maps the position in the fade, 0 at its start and 1 at its end, to a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    NoFade,
    Tri,
    QSin,
    ESin,
    HSin,
    Log,
    IPar,
    Qua,
    Cub,
    Squ,
    Cbr,
    Par,
    Exp,
    IQSin,
    IHSin,
    DESe,
    DESi,
    LoSi,
    Sinc,
    ISinc,
    Quat,
    QuatR,
    QSin2,
    HSin2,
}

/// The curves by their documented names, in the order of their documented option values
/// (`nofade` is -1, `tri` 0, ..., `hsin2` 22).
const NAMES: [(&str, Curve); 24] = [
    ("nofade", Curve::NoFade),
    ("tri", Curve::Tri),
    ("qsin", Curve::QSin),
    ("esin", Curve::ESin),
    ("hsin", Curve::HSin),
    ("log", Curve::Log),
    ("ipar", Curve::IPar),
    ("qua", Curve::Qua),
    ("cub", Curve::Cub),
    ("squ", Curve::Squ),
    ("cbr", Curve::Cbr),
    ("par", Curve::Par),
    ("exp", Curve::Exp),
    ("iqsin", Curve::IQSin),
    ("ihsin", Curve::IHSin),
    ("dese", Curve::DESe),
    ("desi", Curve::DESi),
    ("losi", Curve::LoSi),
    ("sinc", Curve::Sinc),
    ("isinc", Curve::ISinc),
    ("quat", Curve::Quat),
    ("quatr", Curve::QuatR),
    ("qsin2", Curve::QSin2),
    ("hsin2", Curve::HSin2),
];

/// A curve option value: a documented name or its number (-1 to 22).
pub fn curve(s: &str) -> Result<Curve> {
    if let Some(&(_, c)) = NAMES.iter().find(|(n, _)| *n == s) {
        return Ok(c);
    }
    if let Ok(v) = s.trim().parse::<i64>() {
        if (-1..=22).contains(&v) {
            return Ok(NAMES[(v + 1) as usize].1);
        }
    }
    bail!("unknown fade curve '{s}'")
}

/// The logistic function 1 / (1 + e^-x).
fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// The curve's level at position `g` in [0, 1].
fn shape(c: Curve, g: f64) -> f64 {
    match c {
        Curve::NoFade => 1.0,
        Curve::Tri => g,
        Curve::QSin => (g * FRAC_PI_2).sin(),
        Curve::IQSin => FRAC_2_PI * g.asin(),
        Curve::ESin => {
            let u = 2.0 * g - 1.0;
            1.0 - (FRAC_PI_4 * (u * u * u + 1.0)).cos()
        }
        Curve::HSin => (1.0 - (g * PI).cos()) / 2.0,
        Curve::IHSin => FRAC_1_PI * (1.0 - 2.0 * g).acos(),
        // 10^(-5 (1 - g)): -100 dB at the start. 11.512925464970227 = 5 ln 10.
        Curve::Exp => (-11.512925464970227 * (1.0 - g)).exp(),
        Curve::Log => (1.0 + 0.2 * g.log10()).clamp(0.0, 1.0),
        Curve::Par => 1.0 - (1.0 - g).sqrt(),
        Curve::IPar => {
            let u = 1.0 - g;
            1.0 - u * u
        }
        Curve::Qua => g * g,
        Curve::Cub => g * g * g,
        Curve::Squ => g.sqrt(),
        Curve::Cbr => c_cbrt(g),
        Curve::DESe => {
            if g <= 0.5 {
                c_cbrt(2.0 * g) / 2.0
            } else {
                1.0 - c_cbrt(2.0 * (1.0 - g)) / 2.0
            }
        }
        Curve::DESi => {
            if g <= 0.5 {
                let u = 2.0 * g;
                u * u * u / 2.0
            } else {
                let u = 2.0 * (1.0 - g);
                1.0 - u * u * u / 2.0
            }
        }
        Curve::LoSi => {
            let a = 1.0 / (1.0 - 0.787) - 1.0;
            let lo = sigmoid(-a);
            (sigmoid(2.0 * a * (g - 0.5)) - lo) / (sigmoid(a) - lo)
        }
        Curve::Sinc => {
            if g >= 1.0 {
                1.0
            } else {
                let u = PI * (1.0 - g);
                u.sin() / u
            }
        }
        Curve::ISinc => {
            if g <= 0.0 {
                0.0
            } else {
                let u = PI * g;
                1.0 - u.sin() / u
            }
        }
        Curve::Quat => {
            let q = g * g;
            q * q
        }
        Curve::QuatR => g.sqrt().sqrt(),
        Curve::QSin2 => {
            let s = (g * FRAC_PI_2).sin();
            s * s
        }
        Curve::HSin2 => {
            let h = (1.0 - (g * PI).cos()) / 2.0;
            h * h
        }
    }
}

/// The gain at sample `index` of a fade `range` samples long: the level of the curve at
/// index/range (clamped to [0, 1]) between `silence` and `unity`.
pub fn fade_gain(c: Curve, index: i64, range: i64, silence: f64, unity: f64) -> f64 {
    let g = if range > 0 { (index as f64 / range as f64).clamp(0.0, 1.0) } else { 1.0 };
    silence + (unity - silence) * shape(c, g)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_of_every_curve() {
        for &(name, c) in NAMES.iter() {
            let end = fade_gain(c, 100, 100, 0.0, 1.0);
            assert!((end - 1.0).abs() < 1e-9, "{name} ends at {end}");
            let start = fade_gain(c, 0, 100, 0.0, 1.0);
            let want = if c == Curve::NoFade { 1.0 } else { 0.0 };
            // exp starts at -100 dB and sinc at sin(pi)/pi, not exactly at zero.
            assert!((start - want).abs() < 1e-4, "{name} starts at {start}");
        }
    }

    #[test]
    fn names_and_numbers() {
        assert_eq!(curve("qsin").unwrap(), Curve::QSin);
        assert_eq!(curve("-1").unwrap(), Curve::NoFade);
        assert_eq!(curve("22").unwrap(), Curve::HSin2);
        assert!(curve("23").is_err());
        assert!(curve("bogus").is_err());
    }
}
