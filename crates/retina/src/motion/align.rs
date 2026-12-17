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
    /// One moment (one anchor, or agreeing anchors at one engine time): `media = engine +
    /// offset` there only, within `bound_s` (the intersection of their intervals).
    OffsetOnly { anchors: Vec<usize>, engine_s: f64, offset_s: f64, bound_s: f64 },
    /// Two or more consistent anchors.
    Fitted { fit: Fit, rejected: Vec<(usize, &'static str)>, omitted: Omitted },
    /// The anchors contradict each other.
    Contradictory { reason: &'static str, rejected: Vec<(usize, &'static str)>, omitted: Omitted },
}

/// Anchors past [`MAX_ANCHORS`]: not fitted, but checked against the fit.
#[derive(Clone, Debug, Default)]
pub struct Omitted {
    pub total: usize,
    /// Manifest indices of omitted anchors that no admissible line reaches.
    pub inconsistent: Vec<usize>,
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

/// Aligns from the anchors. The result does not depend on their order in the manifest: they
/// are sorted by engine time first. Past [`MAX_ANCHORS`], an evenly spread subset (with both
/// ends) is fitted, and every other anchor is checked against the fit.
pub fn align(anchors: &[Anchor]) -> Alignment {
    let mut sorted: Vec<Anchor> = anchors.to_vec();
    sorted.sort_by(|a, b| {
        a.engine_s.total_cmp(&b.engine_s).then(a.media_s.total_cmp(&b.media_s)).then(a.bound_s.total_cmp(&b.bound_s)).then(a.index.cmp(&b.index))
    });
    let n = sorted.len();
    let (an, rest): (Vec<Anchor>, Vec<Anchor>) = if n > MAX_ANCHORS {
        let keep: std::collections::BTreeSet<usize> = (0..MAX_ANCHORS).map(|k| ((k * (n - 1)) as f64 / (MAX_ANCHORS - 1) as f64).round() as usize).collect();
        let (a, b): (Vec<_>, Vec<_>) = sorted.iter().enumerate().partition(|(i, _)| keep.contains(i));
        (a.into_iter().map(|x| *x.1).collect(), b.into_iter().map(|x| *x.1).collect())
    } else {
        (sorted, vec![])
    };
    let mut omitted = Omitted { total: rest.len(), inconsistent: vec![] };
    let al = align_set(&an);
    match al {
        Alignment::Fitted { fit, rejected, .. } => {
            for x in &rest {
                let (_, lo, hi) = fit.map(x.engine_s);
                if x.media_s - x.bound_s > hi || x.media_s + x.bound_s < lo {
                    omitted.inconsistent.push(x.index);
                }
            }
            omitted.inconsistent.sort_unstable();
            Alignment::Fitted { fit, rejected, omitted }
        }
        Alignment::Contradictory { reason, rejected, .. } => Alignment::Contradictory { reason, rejected, omitted },
        x => x,
    }
}

/// One moment from agreeing anchors at one engine time: the intersection of their intervals.
fn moment(an: &[Anchor]) -> Alignment {
    let lo = an.iter().map(|a| a.media_s - a.bound_s).fold(f64::NEG_INFINITY, f64::max);
    let hi = an.iter().map(|a| a.media_s + a.bound_s).fold(f64::INFINITY, f64::min);
    let mut idx: Vec<usize> = an.iter().map(|a| a.index).collect();
    idx.sort_unstable();
    Alignment::OffsetOnly { anchors: idx, engine_s: an[0].engine_s, offset_s: (lo + hi) / 2.0 - an[0].engine_s, bound_s: ((hi - lo) / 2.0).max(0.0) }
}

fn align_set(an: &[Anchor]) -> Alignment {
    match an.len() {
        0 => return Alignment::None,
        1 => return moment(an),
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
    let consistent = slope_bounds(an).is_some();
    if !distinct(an) && consistent {
        // Agreeing anchors of one moment: an offset there, never a drift.
        return moment(an);
    }
    if let Some(f) = try_set(an).filter(|_| distinct(an)) {
        return Alignment::Fitted { fit: f, rejected: vec![], omitted: Omitted::default() };
    }
    // Contradiction: is there exactly one anchor whose removal resolves it?
    let reset = slope_bounds(an).is_some_and(|(_, hi)| hi <= 0.0);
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
        return Alignment::Fitted {
            fit: f,
            rejected: vec![(an[k].index, "inconsistent with the other anchors beyond their bounds")],
            omitted: Omitted::default(),
        };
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
        omitted: Omitted::default(),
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
        Alignment::OffsetOnly { anchors, engine_s, offset_s, bound_s } => json!({
            "status": "offset_only",
            "why": "one moment matched: an offset at that moment (the intersection of the anchors' intervals there); drift needs a second moment, so no time away from it has a bound",
            "confidence": "low",
            "anchors_used": anchors,
            "offset_s": {"value": r9(*offset_s), "bound_s": r9(*bound_s), "at_engine_s": r9(*engine_s)},
            "drift": {"status": "unknown", "why": "anchors at one engine time permit an offset, never a drift"},
        }),
        Alignment::Fitted { fit, rejected, omitted } => {
            let (d, dlo, dhi) = fit.drift_ppm();
            let width = fit.b_hi - fit.b_lo;
            let (s0, s1) = fit.span();
            let res: Vec<Value> = fit.residuals().iter().map(|&(i, r, b)| json!({"anchor": i, "residual_s": r9(r), "bound_s": r9(b)})).collect();
            let worst = fit.residuals().iter().map(|r| r.1.abs()).fold(0.0, f64::max);
            let (_, lo, hi) = fit.map((s0 + s1) / 2.0);
            json!({
                "status": "aligned",
                "confidence": if !rejected.is_empty() || width > POOR_DRIFT || !omitted.inconsistent.is_empty() { "low" } else if fit.anchors.len() >= 3 && omitted.total == 0 { "high" } else { "medium" },
                "anchors_omitted": {"total": omitted.total, "inconsistent_total": omitted.inconsistent.len(),
                    "inconsistent": omitted.inconsistent.iter().take(100).collect::<Vec<_>>(),
                    "note": "past the cap an evenly spread subset of the anchors, sorted by engine time, is fitted; the others are checked against it"},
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
        Alignment::Contradictory { reason, rejected, omitted } => json!({
            "anchors_omitted": {"total": omitted.total},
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
        let Alignment::Fitted { fit, rejected, .. } = align(&a) else { panic!() };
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
            Alignment::Fitted { rejected, fit, .. } => {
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

    /// Duplicates of one moment: the intersection of their intervals, every anchor named.
    #[test]
    fn duplicate_anchors_intersect() {
        let tick = 0.0005;
        match align(&[an(100.0, 0.25, 0.001 + tick, 0), an(100.0, 0.29, 0.05 + tick, 1)]) {
            Alignment::OffsetOnly { anchors, offset_s, bound_s, .. } => {
                assert_eq!(anchors, [0, 1]);
                let (lo, hi) = (offset_s + 100.0 - bound_s, offset_s + 100.0 + bound_s);
                assert!(lo >= 0.2485 - 1e-12 && hi <= 0.2515 + 1e-12, "{lo} {hi}");
            }
            x => panic!("{x:?}"),
        }
        // Random consistent duplicates: the reported interval is inside every anchor's.
        let mut rng = crate::util::Pcg64::new(11, 2);
        for _ in 0..500 {
            let truth = rng.f64();
            let k = 2 + rng.below(5);
            let set: Vec<Anchor> = (0..k)
                .map(|i| {
                    let b = 0.0005 + rng.f64() * 0.05;
                    an(7.0, truth + (rng.f64() * 2.0 - 1.0) * b * 0.999, b, i)
                })
                .collect();
            let Alignment::OffsetOnly { offset_s, bound_s, anchors, .. } = align(&set) else { panic!() };
            assert_eq!(anchors.len(), k);
            for a in &set {
                assert!(offset_s + 7.0 - bound_s >= a.media_s - a.bound_s - 1e-12 && offset_s + 7.0 + bound_s <= a.media_s + a.bound_s + 1e-12);
            }
        }
    }

    /// Past the cap, the manifest order does not change the conclusion, and anchors that were
    /// not fitted are still checked.
    #[test]
    fn the_cap_is_order_independent() {
        let mk = |rev: bool| {
            let mut v: Vec<Anchor> = (0..1200).map(|i| an(i as f64 * 0.002, i as f64 * 0.002 + if i >= 1000 { 0.3 } else { 0.0 }, 0.002, i)).collect();
            if rev {
                v.reverse();
            }
            align(&v)
        };
        let (a, b) = (mk(false), mk(true));
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
        assert!(matches!(a, Alignment::Contradictory { .. }), "{a:?}");
        // One line, 1200 anchors, one that is not fitted is off by 0.3 s: it is still found.
        let v: Vec<Anchor> = (0..1200).map(|i| an(i as f64 * 0.002, i as f64 * 0.002 + if i == 3 { 0.3 } else { 0.0 }, 0.002, i)).collect();
        match align(&v) {
            Alignment::Fitted { omitted, rejected, .. } => {
                assert_eq!((omitted.total, omitted.inconsistent.clone(), rejected.len()), (200, vec![3], 0));
                let r = report(&align(&v), 1200, 0.001, false);
                assert_eq!(r["confidence"], json!("low"));
            }
            x => panic!("{x:?}"),
        }
    }

    #[test]
    fn close_noisy_anchors_leave_drift_poorly_constrained() {
        let Alignment::Fitted { fit, .. } = align(&[an(0.0, 1.0, 0.005, 0), an(0.01, 1.01, 0.005, 1)]) else { panic!() };
        assert!(fit.b_hi - fit.b_lo > POOR_DRIFT);
        let v = report(&Alignment::Fitted { fit, rejected: vec![], omitted: Omitted::default() }, 2, 1.0 / 90000.0, false);
        assert_eq!(v["drift"]["status"], json!("poorly_constrained"));
        assert_eq!(v["confidence"], json!("low"));
    }
}
