//! Pairing the frames of several video inputs (overlay, hstack, vstack, xstack) and the
//! straight-alpha overlay blend on 4:2:0.
//!
//! Frame pairing with `eof_action`, `shortest` and `repeatlast` was measured with
//! `ffmpeg`. The rounding division by 255 uses the identity in "Three Wrongs Make a Right",
//! IEEE Computer Graphics and Applications, 1995.

use super::super::filter::{rescale, End, VFrame, Q};
use super::super::graph::Opts;
use super::bool_opt;
use crate::media::frame::Yuv;
use anyhow::{bail, Result};
use std::collections::VecDeque;

/// What an input shows before its first picture or after its last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ext {
    /// No output before it starts; the whole output ends after it ends.
    Stop,
    /// It shows nothing.
    Null,
    /// It keeps showing its first (before) or last (after) picture.
    Inf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Waiting,
    Running,
    Finished,
}

/// The next thing an input will show, at a time in the common unit.
enum Next {
    Picture(i64, VFrame),
    /// The input's end; `None` is a time that never comes.
    End(Option<i64>),
}

impl Next {
    fn at(&self) -> Option<i64> {
        match self {
            Next::Picture(t, _) => Some(*t),
            Next::End(t) => *t,
        }
    }
}

/// One synchronised input. The filter pushes into `q` and sets `ended`.
pub struct SyncInput {
    pub q: VecDeque<VFrame>,
    /// No more frames will be pushed.
    pub ended: bool,
    /// Pictures that have become current so far (the current one is number `count - 1`).
    pub count: u64,
    level: u8,
    before: Ext,
    after: Ext,
    pub tb: Q,
    phase: Phase,
    next: Option<Next>,
    current: Option<VFrame>,
    /// Time of the current picture.
    shown_at: i64,
}

pub struct FrameSync {
    pub ins: Vec<SyncInput>,
    /// The common time unit.
    pub tb: Q,
    /// Time of the event [`FrameSync::advance`] reported, in `tb`.
    pub pts: i64,
    /// The output has ended.
    pub eof: bool,
    /// It ended because an input had to stop it (`shortest`).
    stopped: bool,
    /// The synchronising input that ended last.
    last_to_end: usize,
}

fn gcd(a: i64, b: i64) -> i64 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// The common unit of time bases: gcd of the numerators over lcm of the denominators, or
/// 1/1 000 000 when that denominator exceeds 500 000.
pub fn common_unit(tbs: &[Q]) -> Option<Q> {
    let mut acc: Option<(i64, i128)> = None;
    for q in tbs {
        let g = gcd(q.num, q.den).max(1);
        let (n, d) = (q.num / g, q.den / g);
        acc = Some(match acc {
            None => (n, d as i128),
            Some((an, ad)) => {
                let gd = gcd(ad.min(i64::MAX as i128) as i64, d).max(1) as i128;
                (gcd(an, n).max(1), (ad / gd * d as i128).min(i64::MAX as i128))
            }
        });
    }
    acc.map(|(n, d)| if d > 500_000 { Q::new(1, 1_000_000) } else { Q::new(n, d as i64) })
}

/// The pairing of a filter with a main and a second input (overlay, psnr, ssim) from its
/// `eof_action`, `shortest` and `repeatlast` options.
pub fn main_and_second(o: &Opts, name: &str) -> Result<FrameSync> {
    let eof_action = o.get("eof_action").unwrap_or("repeat");
    let shortest = bool_opt(o, &["shortest"], false)?;
    let repeatlast = bool_opt(o, &["repeatlast"], true)?;
    if !matches!(eof_action, "repeat" | "0" | "endall" | "1" | "pass" | "2") {
        bail!("{name}: invalid eof_action '{eof_action}' (repeat, endall, pass)");
    }
    let (mut level, mut main_after, mut second_after) = (1u8, Ext::Inf, Ext::Inf);
    if !repeatlast || matches!(eof_action, "pass" | "2") {
        second_after = Ext::Null;
        level = 0;
    }
    if shortest || matches!(eof_action, "endall" | "1") {
        main_after = Ext::Stop;
        second_after = Ext::Stop;
    }
    Ok(FrameSync::new(&[(2, Ext::Stop, main_after), (level, Ext::Null, second_after)]))
}

impl FrameSync {
    /// One `(level, before, after)` per input.
    pub fn new(spec: &[(u8, Ext, Ext)]) -> FrameSync {
        let ins = spec
            .iter()
            .map(|&(level, before, after)| SyncInput {
                q: VecDeque::new(),
                ended: false,
                count: 0,
                level,
                before,
                after,
                tb: Q::new(1, 1),
                phase: Phase::Waiting,
                next: None,
                current: None,
                shown_at: 0,
            })
            .collect();
        FrameSync { ins, tb: Q::new(1, 1), pts: 0, eof: false, stopped: false, last_to_end: 0 }
    }

    /// Set the inputs' time bases and choose the common unit.
    pub fn configure(&mut self, tbs: &[Q]) {
        for (i, tb) in self.ins.iter_mut().zip(tbs) {
            i.tb = *tb;
        }
        let synced: Vec<Q> = self.ins.iter().filter(|i| i.level > 0).map(|i| i.tb).collect();
        self.tb = common_unit(&synced).unwrap_or_else(|| tbs.first().copied().unwrap_or(Q::new(1, 1)));
    }

    fn active_level(&self) -> u8 {
        self.ins.iter().filter(|i| i.phase != Phase::Finished).map(|i| i.level).max().unwrap_or(0)
    }

    /// Run until an output is due (true: `pts` is its time) or more input is needed or the
    /// output ended (false).
    pub fn advance(&mut self) -> bool {
        while !self.eof {
            // 1. Fill the empty slots.
            for k in 0..self.ins.len() {
                let i = &mut self.ins[k];
                if i.next.is_some() || i.phase == Phase::Finished {
                    continue;
                }
                if let Some(f) = i.q.pop_front() {
                    let t = rescale(f.pts, i.tb, self.tb);
                    i.next = Some(Next::Picture(t, f));
                } else if i.ended {
                    if i.level > 0 {
                        self.last_to_end = k;
                    }
                    i.level = 0;
                    let at = (i.phase == Phase::Running && i.after != Ext::Inf).then(|| i.shown_at + 1);
                    i.next = Some(Next::End(at));
                    if self.ins.iter().all(|i| i.level == 0) {
                        self.eof = true;
                        return false;
                    }
                } else {
                    return false;
                }
            }
            // 2. The event time.
            let Some(t) = self.ins.iter().filter_map(|i| i.next.as_ref().and_then(Next::at)).min() else {
                self.eof = true;
                return false;
            };
            // 3. Move the inputs on.
            let active = self.active_level();
            let mut due = false;
            for i in self.ins.iter_mut() {
                let at_t = i.next.as_ref().is_some_and(|n| n.at() == Some(t));
                let early = i.phase == Phase::Waiting && i.before == Ext::Inf && i.next.is_some();
                if !(at_t || early) {
                    continue;
                }
                match i.next.take().unwrap() {
                    Next::Picture(ts, f) => {
                        i.current = Some(f);
                        i.shown_at = ts;
                        i.phase = Phase::Running;
                        i.count += 1;
                        if i.level == active {
                            due = true;
                        }
                    }
                    Next::End(_) => {
                        i.phase = Phase::Finished;
                        if i.after == Ext::Stop {
                            self.stopped = true;
                            self.eof = true;
                        }
                        if i.after != Ext::Inf {
                            i.current = None;
                        }
                    }
                }
            }
            if self.eof {
                return false;
            }
            // 4. Inputs that must have started.
            if due && self.ins.iter().any(|i| i.before == Ext::Stop && i.phase == Phase::Waiting) {
                due = false;
            }
            if due {
                self.pts = t;
                return true;
            }
        }
        false
    }

    /// When the output ends: with its last event if an input stopped it, else with the input
    /// that ended last.
    pub fn end_time(&self, ends: &[Option<End>]) -> Option<End> {
        if self.stopped {
            return Some((self.pts, self.tb));
        }
        ends.get(self.last_to_end).copied().flatten()
    }

    /// The picture input `k` contributes to the current event, if any.
    pub fn cur(&self, k: usize) -> Option<&VFrame> {
        let i = &self.ins[k];
        match i.phase {
            Phase::Running => i.current.as_ref(),
            Phase::Finished if i.after == Ext::Inf => i.current.as_ref(),
            Phase::Waiting if i.before == Ext::Inf => i.current.as_ref(),
            _ => None,
        }
    }

    /// Input `k`'s picture for the consumer: moved out when no later event can show it again,
    /// copied otherwise.
    pub fn take(&mut self, k: usize) -> Option<VFrame> {
        self.cur(k)?;
        let i = &self.ins[k];
        // Only this input can make outputs while it runs (every other level is lower), and its
        // next picture is already queued, so the current one is replaced before any later
        // event; or nothing of it is shown after its end.
        let alone = self.ins.iter().enumerate().all(|(j, o)| j == k || o.level < i.level);
        let replaced = !i.q.is_empty() || i.after != Ext::Inf;
        if alone && replaced && i.phase == Phase::Running {
            self.ins[k].current.take()
        } else {
            self.ins[k].current.clone()
        }
    }
}

/// Rounding division by 255 for x ≤ 255·255 + 255.
#[inline(always)]
fn d255(x: u32) -> u8 {
    (((x + 128) * 257) >> 16) as u8
}

/// Blend `src` onto `dst` with its top-left corner at luma (x, y) (x and y even, possibly
/// negative). `alpha` is one straight 8-bit alpha per luma sample of `src`; None copies.
pub fn blend(dst: &mut Yuv, src: &Yuv, alpha: Option<&[u8]>, x: i64, y: i64) {
    // Luma.
    let (dw, dh, sw, sh) = (dst.w as i64, dst.h as i64, src.w as i64, src.h as i64);
    let (i0, i1) = ((-x).max(0), sw.min(dw - x));
    let (j0, j1) = ((-y).max(0), sh.min(dh - y));
    if i0 < i1 {
        for j in j0..j1 {
            let s = (j * sw) as usize;
            let d = ((y + j) * dw + x) as usize;
            let (srow, drow) = (&src.y[s + i0 as usize..s + i1 as usize], &mut dst.y[d + i0 as usize..d + i1 as usize]);
            match alpha {
                None => drow.copy_from_slice(srow),
                Some(a) => {
                    let arow = &a[s + i0 as usize..s + i1 as usize];
                    for ((o, &v), &av) in drow.iter_mut().zip(srow).zip(arow) {
                        let av = av as u32;
                        *o = d255(*o as u32 * (255 - av) + v as u32 * av);
                    }
                }
            }
        }
    }
    // Chroma.
    let (cx, cy) = (x.div_euclid(2), y.div_euclid(2));
    let (dcw, dch) = ((dw + 1) / 2, (dh + 1) / 2);
    let (scw, sch) = ((sw + 1) / 2, (sh + 1) / 2);
    let (k0, k1) = ((-cx).max(0), scw.min(dcw - cx));
    let (l0, l1) = ((-cy).max(0), sch.min(dch - cy));
    if k0 >= k1 {
        return;
    }
    for l in l0..l1 {
        let s = (l * scw) as usize;
        let d = ((cy + l) * dcw + cx) as usize;
        match alpha {
            None => {
                let (a, b) = (s + k0 as usize, s + k1 as usize);
                let (c, e) = (d + k0 as usize, d + k1 as usize);
                dst.u[c..e].copy_from_slice(&src.u[a..b]);
                dst.v[c..e].copy_from_slice(&src.v[a..b]);
            }
            Some(a) => {
                let below = l + 1 < sch;
                let r0 = (2 * l * sw) as usize;
                let r1 = r0 + sw as usize;
                for k in k0..k1 {
                    let right = k + 1 < scw;
                    let c0 = (2 * k) as usize;
                    let a00 = a[r0 + c0] as u32;
                    let al = if right && below {
                        (a00 + a[r0 + c0 + 1] as u32 + a[r1 + c0] as u32 + a[r1 + c0 + 1] as u32) / 4
                    } else {
                        let hz = if right { (a00 + a[r0 + c0 + 1] as u32) / 2 } else { a00 };
                        let vt = if below { (a00 + a[r1 + c0] as u32) / 2 } else { a00 };
                        (hz + vt) / 2
                    };
                    let (si, di) = (s + k as usize, d + k as usize);
                    dst.u[di] = d255(dst.u[di] as u32 * (255 - al) + src.u[si] as u32 * al);
                    dst.v[di] = d255(dst.v[di] as u32 * (255 - al) + src.v[si] as u32 * al);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_unit_of_time_bases() {
        assert_eq!(common_unit(&[Q::new(1, 1000), Q::new(1, 1000)]), Some(Q::new(1, 1000)));
        assert_eq!(common_unit(&[Q::new(1, 30), Q::new(1, 25)]), Some(Q::new(1, 150)));
        assert_eq!(common_unit(&[Q::new(1, 25), Q::new(1, 15)]), Some(Q::new(1, 75)));
        assert_eq!(common_unit(&[Q::new(1, 90000), Q::new(1, 48000)]), Some(Q::new(1, 1_000_000)));
        assert_eq!(common_unit(&[Q::new(1001, 30000), Q::new(1001, 24000)]), Some(Q::new(1001, 120000)));
        assert_eq!(common_unit(&[]), None);
    }

    #[test]
    fn chroma_alpha_edges() {
        // 4x4 overlay, alpha 255 except the last column 0: the last chroma column (k = 1) has
        // no right neighbour, so it averages A00 with the sample below only.
        let mut dst = Yuv { w: 4, h: 4, y: vec![0; 16], u: vec![0; 4], v: vec![0; 4] };
        let src = Yuv { w: 4, h: 4, y: vec![255; 16], u: vec![255; 4], v: vec![255; 4] };
        let mut a = vec![255u8; 16];
        for r in 0..4 {
            a[r * 4 + 3] = 0;
        }
        blend(&mut dst, &src, Some(&a), 0, 0);
        assert_eq!(dst.y[3], 0);
        assert_eq!(dst.y[2], 255);
        // k = 0, j = 0: both neighbours exist: (255·4)/4.
        assert_eq!(dst.u[0], 255);
        // k = 1, j = 0: no right, below exists: h = 255, v = 255 → 255 (A01 = 0 is not read).
        assert_eq!(dst.u[1], 255);
    }
}
