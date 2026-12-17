//! Engine time to media time, from explicit anchors only (RM-02).
//!
//! An anchor says that engine time `e` was shown at media time `m`, within `u` seconds. Its
//! bound here is `u` plus half a tick of the media's time base (the time quantization of `m`).
//! The model is a line, `m = a + b·(e - e_ref)`: `a` is the offset at `e_ref`, `b - 1` the drift.
//!
//! - No anchor: nothing is aligned.
//! - One anchor: an offset at that anchor, never a drift. Away from it the error is unbounded,
//!   so nothing is mapped with a bound.
//! - Two or more: every line that passes within every anchor's bound is admissible. The drift
//!   bounds are those of the admissible lines; a mapped time is the range of the admissible
//!   lines there (a rigorous enclosure, from each anchor and the slope bounds).
//! - Anchors no line can satisfy contradict each other. When dropping exactly one anchor makes
//!   the rest consistent, and only one such anchor exists, it is rejected and named; otherwise
//!   nothing is aligned. A line that must run backwards (media time falling as engine time
//!   rises) is a clock reset or misordered anchors, never a fit.

use serde_json::{json, Value};

/// Most anchors used (the fit is quadratic in their number); later ones are listed as unused.
pub const MAX_ANCHORS: usize = 1000;
/// A drift bound wider than this (relative) is reported as poorly constrained.
pub const POOR_DRIFT: f64 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub engine_s: f64,
    pub media_s: f64,
    /// The anchor's own bound plus the media time quantization, seconds.
    pub bound_s: f64,
    /// Index in the manifest.
    pub index: usize,
}

/// An admissible set of lines.
#[derive(Clone, Debug)]
pub struct Fit {
    /// Anchors used.
    pub anchors: Vec<Anchor>,
    /// Slope bounds (media seconds per engine second).
    pub b_lo: f64,
    pub b_hi: f64,
    /// A point estimate: weighted least squares, held inside the admissible slopes.
    pub b: f64,
    pub a: f64,
    pub e_ref: f64,
}

#[derive(Clone, Debug)]
pub enum Alignment {
    /// No anchor.
    None,
    /// One anchor: `media = engine + offset` at that anchor only.
    OffsetOnly { anchor: Anchor, offset_s: f64 },
    /// Two or more consistent anchors.
    Fitted { fit: Fit, rejected: Vec<(usize, &'static str)> },
    /// The anchors contradict each other.
    Contradictory { reason: &'static str, rejected: Vec<(usize, &'static str)> },
}

/// Slope bounds of the lines that pass within every anchor's bound; `None` when there is none.
/// Anchors at the same engine time must agree within their bounds.
fn slope_bounds(an: &[Anchor]) -> Option<(f64, f64)> {
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for i in 0..an.len() {
        for j in i + 1..an.len() {
            let (p, q) = if an[i].engine_s <= an[j].engine_s { (an[i], an[j]) } else { (an[j], an[i]) };
            let de = q.engine_s - p.engine_s;
            let u = p.bound_s + q.bound_s;
            if de <= 1e-12 {
                if (q.media_s - p.media_s).abs() > u {
                    return None;
                }
                continue;
            }
            lo = lo.max((q.media_s - p.media_s - u) / de);
            hi = hi.min((q.media_s - p.media_s + u) / de);
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// Admissible lines for consistent anchors (at least two distinct engine times).
fn fit(an: &[Anchor], b_lo: f64, b_hi: f64) -> Fit {
    let w: Vec<f64> = an.iter().map(|a| 1.0 / a.bound_s.max(1e-9).powi(2)).collect();
    let sw: f64 = w.iter().sum();
    let e_ref = an.iter().zip(&w).map(|(a, w)| a.engine_s * w).sum::<f64>() / sw;
    let m_ref = an.iter().zip(&w).map(|(a, w)| a.media_s * w).sum::<f64>() / sw;
    let sxx: f64 = an.iter().zip(&w).map(|(a, w)| w * (a.engine_s - e_ref).powi(2)).sum();
    let sxy: f64 = an.iter().zip(&w).map(|(a, w)| w * (a.engine_s - e_ref) * (a.media_s - m_ref)).sum();
    let b = if sxx > 0.0 { sxy / sxx } else { 1.0 };
    let b = if b.is_finite() { b.clamp(b_lo.max(f64::MIN), b_hi.min(f64::MAX)) } else { (b_lo + b_hi) / 2.0 };
    let b = if b.is_finite() { b } else { 1.0 };
    // The offset at e_ref: the middle of what every anchor allows with this slope.
    let lo = an.iter().map(|x| x.media_s - x.bound_s - b * (x.engine_s - e_ref)).fold(f64::NEG_INFINITY, f64::max);
    let hi = an.iter().map(|x| x.media_s + x.bound_s - b * (x.engine_s - e_ref)).fold(f64::INFINITY, f64::min);
    let a = if lo <= hi { (lo + hi) / 2.0 } else { m_ref };
    Fit { anchors: an.to_vec(), b_lo, b_hi, b, a, e_ref }
}

/// Aligns from the anchors.
pub fn align(anchors: &[Anchor]) -> Alignment {
    let an: Vec<Anchor> = anchors.iter().take(MAX_ANCHORS).copied().collect();
    match an.len() {
        0 => return Alignment::None,
        1 => return Alignment::OffsetOnly { anchor: an[0], offset_s: an[0].media_s - an[0].engine_s },
        _ => {}
    }
    let distinct = |v: &[Anchor]| v.iter().any(|a| (a.engine_s - v[0].engine_s).abs() > 1e-12);
    let try_set = |v: &[Anchor]| -> Option<Fit> {
        let (lo, hi) = slope_bounds(v)?;
        if hi <= 0.0 {
            return None;
        }
        Some(fit(v, lo.max(0.0), hi))
    };
    if let Some(f) = try_set(&an) {
        if !distinct(&an) {
            // Agreeing duplicates of one moment: still a single offset.
            let m = an.iter().map(|a| a.media_s).sum::<f64>() / an.len() as f64;
            let mut anchor = an[0];
            anchor.media_s = m;
            anchor.bound_s = an.iter().map(|a| a.bound_s).fold(f64::INFINITY, f64::min);
            let _ = f;
            return Alignment::OffsetOnly { anchor, offset_s: m - anchor.engine_s };
        }
        return Alignment::Fitted { fit: f, rejected: vec![] };
    }
    // Contradiction: is there exactly one anchor whose removal resolves it?
    let reset = slope_bounds(&an).is_some_and(|(_, hi)| hi <= 0.0);
    let mut fixes = vec![];
    if an.len() >= 3 {
        for k in 0..an.len() {
            let rest: Vec<Anchor> = an.iter().enumerate().filter(|(i, _)| *i != k).map(|(_, a)| *a).collect();
            if distinct(&rest) && try_set(&rest).is_some() {
                fixes.push(k);
            }
        }
    }
    if fixes.len() == 1 {
        let k = fixes[0];
        let rest: Vec<Anchor> = an.iter().enumerate().filter(|(i, _)| *i != k).map(|(_, a)| *a).collect();
        let f = try_set(&rest).unwrap();
        return Alignment::Fitted { fit: f, rejected: vec![(an[k].index, "inconsistent with the other anchors beyond their bounds")] };
    }
    Alignment::Contradictory {
        reason: if reset {
            "media time falls while engine time rises between anchors: a clock reset or misordered anchors"
        } else if fixes.len() > 1 {
            "the anchors contradict each other and no single anchor can be singled out"
        } else {
            "no line passes within every anchor's bound"
        },
        rejected: vec![],
    }
}

impl Fit {
    /// The admissible media times at engine time `e`: (estimate, low, high).
    pub fn map(&self, e: f64) -> (f64, f64, f64) {
        let mut lo = f64::NEG_INFINITY;
        let mut hi = f64::INFINITY;
        for x in &self.anchors {
            let d = e - x.engine_s;
            let (slo, shi) = if d >= 0.0 { (self.b_lo, self.b_hi) } else { (self.b_hi, self.b_lo) };
            lo = lo.max(x.media_s - x.bound_s + slo * d);
            hi = hi.min(x.media_s + x.bound_s + shi * d);
        }
        let est = (self.a + self.b * (e - self.e_ref)).clamp(lo.min(hi), hi.max(lo));
        (est, lo, hi)
    }

    /// The engine range the anchors span.
    pub fn span(&self) -> (f64, f64) {
        let lo = self.anchors.iter().map(|a| a.engine_s).fold(f64::INFINITY, f64::min);
        let hi = self.anchors.iter().map(|a| a.engine_s).fold(f64::NEG_INFINITY, f64::max);
        (lo, hi)
    }

    /// Drift in parts per million: (estimate, low, high).
    pub fn drift_ppm(&self) -> (f64, f64, f64) {
        ((self.b - 1.0) * 1e6, (self.b_lo - 1.0) * 1e6, (self.b_hi - 1.0) * 1e6)
    }

    pub fn residuals(&self) -> Vec<(usize, f64, f64)> {
        self.anchors.iter().map(|x| (x.index, x.media_s - (self.a + self.b * (x.engine_s - self.e_ref)), x.bound_s)).collect()
    }
}

fn r3(x: f64) -> Value {
    if x.is_finite() {
        json!((x * 1e3).round() / 1e3 + 0.0)
    } else {
        Value::Null
    }
}

fn r9(x: f64) -> Value {
    if x.is_finite() {
        json!(super::r9(x))
    } else {
        Value::Null
    }
}

/// The `alignment` section of a cadence report.
pub fn report(al: &Alignment, anchors_total: usize, tick_s: f64, wall: bool) -> Value {
    let mut v = match al {
        Alignment::None => json!({
            "status": "unknown",
            "why": "no anchors: engine time cannot be placed on the media timeline",
            "confidence": "none",
            "offset_s": null,
            "drift": {"status": "unknown", "why": "no anchors"},
        }),
        Alignment::OffsetOnly { anchor, offset_s } => json!({
            "status": "offset_only",
            "why": "one moment matched: an offset at that moment; drift needs a second anchor, so no time away from it has a bound",
            "confidence": "low",
            "anchors_used": [anchor.index],
            "offset_s": {"value": r9(*offset_s), "bound_s": r9(anchor.bound_s), "at_engine_s": r9(anchor.engine_s)},
            "drift": {"status": "unknown", "why": "one anchor permits an offset, never a drift"},
        }),
        Alignment::Fitted { fit, rejected } => {
            let (d, dlo, dhi) = fit.drift_ppm();
            let width = fit.b_hi - fit.b_lo;
            let (s0, s1) = fit.span();
            let res: Vec<Value> = fit.residuals().iter().map(|&(i, r, b)| json!({"anchor": i, "residual_s": r9(r), "bound_s": r9(b)})).collect();
            let worst = fit.residuals().iter().map(|r| r.1.abs()).fold(0.0, f64::max);
            let (_, lo, hi) = fit.map((s0 + s1) / 2.0);
            json!({
                "status": "aligned",
                "confidence": if !rejected.is_empty() || width > POOR_DRIFT { "low" } else if fit.anchors.len() >= 3 { "high" } else { "medium" },
                "anchors_used": fit.anchors.iter().map(|a| a.index).collect::<Vec<_>>(),
                "anchors_rejected": rejected.iter().map(|(i, why)| json!({"anchor": i, "why": why})).collect::<Vec<_>>(),
                "model": "media_s = reference_media_s + rate * (engine_s - reference_engine_s)",
                "reference_media_s": r9(fit.a),
                "reference_engine_s": r9(fit.e_ref),
                "offset_s": {"value": r9(fit.a - fit.e_ref), "at_engine_s": r9(fit.e_ref), "note": "media_s - engine_s at the reference"},
                "rate": {"value": fit.b, "low": fit.b_lo, "high": fit.b_hi},
                "drift": {
                    "status": if width > POOR_DRIFT { "poorly_constrained" } else if dlo > 0.0 || dhi < 0.0 { "detected" } else { "not_detected" },
                    "ppm": r3(d), "ppm_low": r3(dlo), "ppm_high": r3(dhi),
                },
                "residuals": res,
                "max_abs_residual_s": r9(worst),
                "uncertainty": {
                    "mid_span_half_width_s": r9((hi - lo) / 2.0),
                    "includes_time_quantization_s": r9(tick_s / 2.0),
                    "interpolation_engine_s": [r9(s0), r9(s1)],
                    "outside_span": "extrapolated: the bound grows with the distance at the drift bounds",
                },
            })
        }
        Alignment::Contradictory { reason, rejected } => json!({
            "status": "contradictory",
            "why": reason,
            "confidence": "none",
            "anchors_rejected": rejected.iter().map(|(i, why)| json!({"anchor": i, "why": why})).collect::<Vec<_>>(),
            "offset_s": null,
            "drift": {"status": "unknown", "why": "the anchors contradict each other"},
        }),
    };
    v["anchors_total"] = json!(anchors_total);
    v["anchors_considered"] = json!(anchors_total.min(MAX_ANCHORS));
    v["basis"] = json!("explicit anchors from the manifest only; each bound is the anchor's uncertainty_s plus half a media tick");
    if wall {
        v["clock_note"] = json!("a wall clock can jump: a jump between anchors shows as a contradiction, never as drift");
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn an(e: f64, m: f64, u: f64, i: usize) -> Anchor {
        Anchor { engine_s: e, media_s: m, bound_s: u, index: i }
    }

    #[test]
    fn one_anchor_is_an_offset_only() {
        match align(&[an(100.0, 0.25, 0.002, 0)]) {
            Alignment::OffsetOnly { offset_s, .. } => assert!((offset_s + 99.75).abs() < 1e-12),
            x => panic!("{x:?}"),
        }
        // Agreeing duplicates are still one moment.
        assert!(matches!(align(&[an(100.0, 0.25, 0.002, 0), an(100.0, 0.251, 0.002, 1)]), Alignment::OffsetOnly { .. }));
        // Disagreeing duplicates contradict.
        assert!(matches!(align(&[an(100.0, 0.25, 0.002, 0), an(100.0, 0.3, 0.002, 1)]), Alignment::Contradictory { .. }));
    }

    #[test]
    fn drift_is_bounded_by_the_anchors() {
        // 500 ppm, offset 0.5 s, anchors every 10 s with ±1 ms.
        let a: Vec<Anchor> = (0..5).map(|k| an(10.0 * k as f64, 0.5 + 1.0005 * 10.0 * k as f64, 0.001, k)).collect();
        let Alignment::Fitted { fit, rejected } = align(&a) else { panic!() };
        assert!(rejected.is_empty());
        let (d, lo, hi) = fit.drift_ppm();
        assert!((d - 500.0).abs() < 1.0 && lo <= 500.0 && hi >= 500.0 && lo > 0.0, "{d} {lo} {hi}");
        let (m, mlo, mhi) = fit.map(20.0);
        assert!((m - 20.51).abs() < 1e-6 && mlo <= 20.51 && mhi >= 20.51 && mhi - mlo <= 0.002 + 1e-9);
        // Outside the span the enclosure widens.
        let (_, lo2, hi2) = fit.map(100.0);
        assert!(hi2 - lo2 > mhi - mlo);
    }

    #[test]
    fn one_bad_anchor_is_named_and_a_reset_is_refused() {
        let mut a: Vec<Anchor> = (0..4).map(|k| an(k as f64, 2.0 + k as f64, 0.001, k)).collect();
        a[2].media_s += 0.2;
        match align(&a) {
            Alignment::Fitted { rejected, fit } => {
                assert_eq!(rejected.len(), 1);
                assert_eq!(rejected[0].0, 2);
                assert_eq!(fit.anchors.len(), 3);
            }
            x => panic!("{x:?}"),
        }
        // Media time falls: a reset, not a fit.
        let r = align(&[an(0.0, 5.0, 0.001, 0), an(1.0, 1.0, 0.001, 1)]);
        assert!(matches!(r, Alignment::Contradictory { reason, .. } if reason.contains("reset")), "{r:?}");
        // Two anchors that disagree beyond any single culprit: nothing aligned.
        let r = align(&[an(0.0, 0.0, 0.001, 0), an(1.0, 1.0, 0.001, 1), an(2.0, 2.5, 0.001, 2), an(3.0, 3.6, 0.001, 3)]);
        assert!(matches!(r, Alignment::Contradictory { .. }), "{r:?}");
    }

    #[test]
    fn close_noisy_anchors_leave_drift_poorly_constrained() {
        let Alignment::Fitted { fit, .. } = align(&[an(0.0, 1.0, 0.005, 0), an(0.01, 1.01, 0.005, 1)]) else { panic!() };
        assert!(fit.b_hi - fit.b_lo > POOR_DRIFT);
        let v = report(&Alignment::Fitted { fit, rejected: vec![] }, 2, 1.0 / 90000.0, false);
        assert_eq!(v["drift"]["status"], json!("poorly_constrained"));
        assert_eq!(v["confidence"], json!("low"));
    }
}
