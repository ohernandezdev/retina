//! Repeat evidence (`--repeat-details`): exact frame copies, near-identical changes and the
//! inferred stutter heuristic, kept apart. One collector serves `qa`, `analyze --scan full`,
//! `inspect --stats-only` and `motion cadence`, so the same frame gets the same answer from each.
//!
//! - **Exact adjacency** compares the decoder's visible samples of a frame with those of the
//!   frame before it ([`NativeView`]), byte for byte, with their layout: size, bit depth, alpha,
//!   range and matrix. Scaled, converted or hardware-decoded pictures cannot prove equality:
//!   their equal pairs are reported as unknown (their unequal pairs are unequal, because the same
//!   conversion of the same samples gives the same result).
//! - **Exact recurrences** (only with a search window) find a picture that returns after at
//!   least one different picture, verified byte for byte: a fingerprint match alone is a
//!   candidate, never a result.
//! - **Near-identical** pairs are verified unequal with a motion score `M` of at most
//!   [`NEAR_MAX`] on the shared analysis representation.
//! - **Inferred stutter** is the heuristic of `qa` and `analyze` (a dip of `M` below a tenth of
//!   the upper median of 25 scores around it), computed in a stream with the same answers as
//!   [`crate::fast::repeat_runs`]. It is independent of the copy evidence.
//!
//! Frame ids are absolute display indices. Ranges are half-open `[start, end)` of later ids,
//! with `previous_frame = start - 1`. A missing or undecodable frame is never bridged: its pairs
//! are unknown and the stutter context restarts after it. Totals are uncapped; listings keep the
//! first [`LISTED`] events of each kind; an optional NDJSON stream lists every event.

use crate::media::decode::NativeView;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;

/// Version of the `repeat_details` object.
pub const VERSION: u32 = 1;
/// Largest motion score (8-bit levels) of a near-identical pair.
pub const NEAR_MAX: f32 = 0.10;
/// Scores in the stutter heuristic's median window.
pub const STUTTER_WINDOW: usize = 25;
/// Scores after a candidate that its median window holds (the window is `[i-12, i+13)`).
pub const STUTTER_LOOKAHEAD: usize = 12;
/// Events listed per kind; totals count them all.
pub const LISTED: usize = 20;
/// Bytes of native pictures kept to verify recurrences.
pub const CACHE_BYTES: usize = 256 << 20;
/// Longest recurrence search window, frames.
pub const MAX_SEARCH_WINDOW: usize = 100_000;

pub const MOTION_BASIS: &str = "yuv420_8bit_limited_max_luma_weighted_mean";
pub const EXACT_BASIS: &str = "native_visible_samples";

/// What the comparison of one frame with the one before it established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pair {
    Exact,
    Unequal,
    Unknown(&'static str),
}

/// A frame's samples for the exact comparison, made on the decoder's threads.
#[derive(Clone, Debug)]
pub enum Native {
    /// The decoder's own samples, serialized canonically (layout header, then rows without
    /// padding; high bit depth samples little-endian).
    Exact { bytes: Vec<u8>, hash: Option<u64> },
    /// Samples the decoder converted: inequality is proven, equality is not.
    Derived { bytes: Vec<u8>, reason: &'static str },
    /// No samples to compare.
    Unavailable(&'static str),
}

/// Bytes in a canonical layout header.
const HEADER: usize = 16;

/// Serializes a picture's visible samples. `hash` adds a fingerprint (for recurrences).
pub fn native_of(n: &NativeView, hash: bool) -> Native {
    let p = &n.planes;
    let (w, h) = (p.w, p.h);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let hi = p.hi;
    let depth = if hi.is_some() { n.bit_depth.max(9) } else { 8 };
    let bps = if hi.is_some() { 2 } else { 1 };
    let alpha = p.a.is_some();
    let size = HEADER + bps * (w * h + 2 * cw * ch) + if alpha { w * h } else { 0 };
    let mut b = Vec::with_capacity(size);
    b.extend_from_slice(&(w as u32).to_le_bytes());
    b.extend_from_slice(&(h as u32).to_le_bytes());
    b.extend_from_slice(&[depth as u8, 1 /* 4:2:0 */, alpha as u8, n.full_range as u8]);
    b.extend_from_slice(&n.matrix.to_le_bytes());
    match hi {
        Some(hi) => {
            for (plane, pw, ph, stride) in [(hi.y, w, h, hi.sy), (hi.u, cw, ch, hi.suv), (hi.v, cw, ch, hi.suv)] {
                for r in 0..ph {
                    for &x in &plane[r * stride..r * stride + pw] {
                        b.extend_from_slice(&x.to_le_bytes());
                    }
                }
            }
        }
        None => {
            for (plane, pw, ph, stride) in [(p.y, w, h, p.sy), (p.u, cw, ch, p.suv), (p.v, cw, ch, p.suv)] {
                for r in 0..ph {
                    b.extend_from_slice(&plane[r * stride..r * stride + pw]);
                }
            }
        }
    }
    if let Some(a) = p.a {
        for r in 0..h {
            b.extend_from_slice(&a[r * p.sy..r * p.sy + w]);
        }
    }
    match n.derived {
        Some(reason) => Native::Derived { bytes: b, reason },
        None => {
            let hash = hash.then(|| fingerprint(&b));
            Native::Exact { bytes: b, hash }
        }
    }
}

/// A fast 64-bit fingerprint. A match is only a candidate: bytes decide.
pub fn fingerprint(b: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h: u64 = (b.len() as u64).wrapping_mul(K);
    let mut chunks = b.chunks_exact(8);
    for c in &mut chunks {
        let x = u64::from_le_bytes(c.try_into().unwrap());
        h = (h ^ x).wrapping_mul(K).rotate_left(29);
    }
    for &x in chunks.remainder() {
        h = (h ^ x as u64).wrapping_mul(K).rotate_left(29);
    }
    h ^ (h >> 31)
}

/// The layout header of two serialized pictures agree.
fn same_layout(a: &[u8], b: &[u8]) -> bool {
    a.len() >= HEADER && b.len() >= HEADER && a[..HEADER] == b[..HEADER]
}

/// Compares a frame with the one before it.
pub fn compare(prev: &Native, cur: &Native) -> Pair {
    use Native::*;
    match (prev, cur) {
        (Unavailable(r), _) | (_, Unavailable(r)) => Pair::Unknown(r),
        (Exact { bytes: a, .. }, Exact { bytes: b, .. }) => {
            if !same_layout(a, b) {
                Pair::Unknown("layout_mismatch")
            } else if a == b {
                Pair::Exact
            } else {
                Pair::Unequal
            }
        }
        (Exact { bytes: a, .. } | Derived { bytes: a, .. }, Exact { bytes: b, .. } | Derived { bytes: b, .. }) => {
            let reason = match (prev, cur) {
                (Derived { reason, .. }, _) | (_, Derived { reason, .. }) => *reason,
                _ => "derived",
            };
            if !same_layout(a, b) {
                Pair::Unknown("layout_mismatch")
            } else if a == b {
                Pair::Unknown(reason)
            } else {
                Pair::Unequal
            }
        }
    }
}

/// The stutter heuristic of `qa` and `analyze` over a stream of scores: the same runs as
/// [`crate::fast::repeat_runs`] on the same scores, with [`STUTTER_WINDOW`] scores of state.
/// Local index 0 is the zero sentinel of the segment's first frame.
#[derive(Debug, Default)]
pub struct StutterStream {
    /// The last [`STUTTER_WINDOW`] scores.
    ring: VecDeque<f32>,
    /// Scores received.
    n: usize,
    /// The next local index to decide.
    next: usize,
    /// The open run: (first local index, threshold).
    run: Option<(usize, f32)>,
    /// Closed runs: (first local index, frames).
    pub out: Vec<(usize, usize)>,
}

impl StutterStream {
    pub fn new() -> StutterStream {
        StutterStream { next: 1, ..Default::default() }
    }

    fn value(&self, i: usize) -> f32 {
        self.ring[i + self.ring.len() - self.n]
    }

    /// Decides local index `i` with the median window `[lo, hi)`.
    fn decide(&mut self, i: usize, hi: usize) {
        let d = self.value(i);
        if let Some((s, thr)) = self.run {
            if d < thr {
                return;
            }
            self.out.push((s, i - s));
            self.run = None;
        }
        let lo = hi.saturating_sub(STUTTER_WINDOW);
        let mut nb: Vec<f32> = (lo..hi).map(|j| self.value(j)).collect();
        let local = crate::util::median(&mut nb);
        if local > 0.5 && d < 0.1 * local {
            self.run = Some((i, 0.1 * local));
        }
    }

    pub fn push(&mut self, score: f32) {
        if self.ring.len() == STUTTER_WINDOW {
            self.ring.pop_front();
        }
        self.ring.push_back(score);
        self.n += 1;
        while self.next + STUTTER_LOOKAHEAD < self.n {
            let i = self.next;
            self.decide(i, i + STUTTER_LOOKAHEAD + 1);
            self.next += 1;
        }
    }

    /// End of the segment: the remaining candidates use the last scores as their window.
    pub fn finish(&mut self) {
        while self.next < self.n {
            let i = self.next;
            self.decide(i, self.n);
            self.next += 1;
        }
        if let Some((s, _)) = self.run.take() {
            self.out.push((s, self.n - s));
        }
    }

    /// The context stops (not the segment): the open run is cut where the scores stop; the
    /// undecided candidates are dropped.
    pub fn stop(&mut self) {
        if let Some((s, _)) = self.run.take() {
            self.out.push((s, self.next - s));
        }
    }

    /// Runs decided so far, taken.
    pub fn take(&mut self) -> Vec<(usize, usize)> {
        std::mem::take(&mut self.out)
    }
}

/// Settings of a collector.
pub struct Opts {
    /// Later frame ids reported, `[first, end)`.
    pub report: (usize, usize),
    /// Display frames in the file.
    pub frames: usize,
    /// Recurrence search: frames looked back.
    pub search_window: Option<usize>,
    /// Bytes of pictures kept to verify recurrences.
    pub cache_bytes: usize,
    /// Every event as NDJSON.
    pub events: Option<Box<dyn Write + Send>>,
    /// Analysis size (w, h).
    pub motion_size: (usize, usize),
    /// `full` (the whole file), `window` (a window with context read before it).
    pub scope: &'static str,
    /// Seconds from the first frame to frame `i` (`times[frames]` is the end).
    pub times: Vec<f64>,
    /// Events listed per kind ([`LISTED`] by default); totals count them all.
    pub listed: usize,
}

/// A run of one kind under construction or listed.
#[derive(Clone, Debug)]
struct Run {
    start: usize,
    end: usize,
    max_score: f32,
    reason: Option<&'static str>,
    clipped: bool,
}

#[derive(Default)]
struct Kind {
    runs_total: u64,
    frames_total: u64,
    listed: Vec<Run>,
    open: Option<Run>,
}

impl Kind {
    /// Extends the open run with later id `i`, or opens one; returns the run this closes.
    fn extend(&mut self, i: usize, score: f32, reason: Option<&'static str>) -> Option<Run> {
        if let Some(r) = &mut self.open {
            if r.end == i && r.reason == reason {
                r.end = i + 1;
                r.max_score = r.max_score.max(score);
                return None;
            }
        }
        let closed = self.open.take();
        self.open = Some(Run { start: i, end: i + 1, max_score: score, reason, clipped: false });
        closed
    }
    fn record(&mut self, r: Run, limit: usize) -> Run {
        self.runs_total += 1;
        self.frames_total += (r.end - r.start) as u64;
        if self.listed.len() < limit {
            self.listed.push(r.clone());
        }
        r
    }
}

/// A picture segment kept for the recurrence search.
struct Seen {
    first: usize,
    last: usize,
    hash: u64,
    bytes: Option<Arc<Vec<u8>>>,
}

#[derive(Default)]
struct Recur {
    window: usize,
    index: VecDeque<Seen>,
    cache_used: usize,
    events_total: u64,
    listed: Vec<(usize, usize)>,
    unknown_candidates: u64,
    /// Frames where the search restarted (a gap or an unknown pair).
    restarts: u64,
}

/// Collects the evidence of one ordered decode pass.
pub struct Collector {
    o: Opts,
    prev: Option<(usize, Native)>,
    /// The current stutter segment and the absolute id of its local index 0.
    stutter: StutterStream,
    seg_base: usize,
    exact: Kind,
    near: Kind,
    stutter_k: Kind,
    unknown: Kind,
    eligible: u64,
    compared: u64,
    exact_pairs: u64,
    unequal_pairs: u64,
    unknown_pairs: u64,
    unknown_by_reason: std::collections::BTreeMap<&'static str, u64>,
    recur: Option<Recur>,
    /// The id of the last frame received.
    last: Option<usize>,
    /// Representation of the first frame (for the report).
    representation: Option<Value>,
    io_error: Option<String>,
    /// Test hook: a fingerprint that collides on purpose.
    pub collide: bool,
    /// Every exact adjacent run, when kept (cap, runs).
    exact_runs: Option<(usize, Vec<(usize, usize)>)>,
}

impl Collector {
    pub fn new(o: Opts) -> Collector {
        let recur = o.search_window.map(|w| Recur { window: w, ..Default::default() });
        Collector {
            o,
            prev: None,
            stutter: StutterStream::new(),
            seg_base: 0,
            exact: Kind::default(),
            near: Kind::default(),
            stutter_k: Kind::default(),
            unknown: Kind::default(),
            eligible: 0,
            compared: 0,
            exact_pairs: 0,
            unequal_pairs: 0,
            unknown_pairs: 0,
            unknown_by_reason: Default::default(),
            recur,
            last: None,
            representation: None,
            io_error: None,
            collide: false,
            exact_runs: None,
        }
    }

    /// Also keeps every exact adjacent run (up to `cap`) for [`Collector::finish_with_runs`];
    /// the report's listing stays at its limit.
    pub fn keep_exact_runs(&mut self, cap: usize) {
        self.exact_runs = Some((cap, vec![]));
    }

    /// Whether fingerprints are needed on the decoder's threads.
    pub fn wants_hash(&self) -> bool {
        self.o.search_window.is_some()
    }

    fn in_report(&self, i: usize) -> bool {
        i >= self.o.report.0.max(1) && i < self.o.report.1
    }

    fn emit(&mut self, kind: &str, r: &Run) {
        let Some(w) = self.o.events.as_mut() else { return };
        let (s, e) = (r.start, r.end);
        let t = |i: usize| self.o.times.get(i).copied().map(crate::motion::r9);
        let mut v = json!({"kind": kind, "frame_range": [s, e], "previous_frame": s - 1, "start_s": t(s), "end_s": t(e)});
        if kind == "near_identical" {
            v["max_score"] = json!(round6(r.max_score));
        }
        if let Some(reason) = r.reason {
            v["reason"] = json!(reason);
        }
        if r.clipped {
            v["clipped"] = json!(true);
        }
        if let Err(e) = writeln!(w, "{v}") {
            self.io_error.get_or_insert(e.to_string());
        }
    }

    fn emit_recurrence(&mut self, frame: usize, matches: usize) {
        let Some(w) = self.o.events.as_mut() else { return };
        let t = |i: usize| self.o.times.get(i).copied().map(crate::motion::r9);
        let v = json!({"kind": "exact_recurrence", "frame": frame, "matches_frame": matches, "t_s": t(frame), "matches_t_s": t(matches)});
        if let Err(e) = writeln!(w, "{v}") {
            self.io_error.get_or_insert(e.to_string());
        }
    }

    /// Clips a closed run to the reported range and records it.
    fn finish_run(&mut self, which: u8, r: Option<Run>) {
        let Some(mut r) = r else { return };
        let (a, b) = (self.o.report.0.max(1), self.o.report.1);
        let (s, e) = (r.start.max(a), r.end.min(b));
        if s >= e {
            return;
        }
        r.clipped = s != r.start || e != r.end;
        r.start = s;
        r.end = e;
        let (k, name) = match which {
            0 => (&mut self.exact, "exact_adjacent"),
            1 => (&mut self.near, "near_identical"),
            2 => (&mut self.stutter_k, "inferred_stutter"),
            _ => (&mut self.unknown, "unknown_pair"),
        };
        let r = k.record(r, self.o.listed);
        if which == 0 {
            if let Some((cap, v)) = self.exact_runs.as_mut() {
                if v.len() < *cap {
                    v.push((r.start, r.end));
                }
            }
        }
        self.emit(name, &r);
    }

    fn close_pair_runs(&mut self) {
        for which in 0..4u8 {
            let r = match which {
                0 => self.exact.open.take(),
                1 => self.near.open.take(),
                2 => None,
                _ => self.unknown.open.take(),
            };
            self.finish_run(which, r);
        }
    }

    fn flush_stutter(&mut self, eof: bool) {
        if eof {
            self.stutter.finish();
        } else {
            self.stutter.stop();
        }
        self.drain_stutter();
        self.stutter = StutterStream::new();
    }

    fn drain_stutter(&mut self) {
        for (s, n) in self.stutter.take() {
            let r = Run { start: self.seg_base + s, end: self.seg_base + s + n, max_score: 0.0, reason: None, clipped: false };
            self.finish_run(2, Some(r));
        }
    }

    fn pair(&mut self, i: usize, p: Pair, score: f32) {
        // Runs are followed outside the reported range too, so that a run cut by it says so.
        let counted = self.in_report(i);
        if counted {
            self.eligible += 1;
        }
        let (k_exact, k_near, k_unknown): (Option<()>, Option<f32>, Option<&'static str>) = match p {
            Pair::Exact => {
                if counted {
                    self.compared += 1;
                    self.exact_pairs += 1;
                }
                (Some(()), None, None)
            }
            Pair::Unequal => {
                if counted {
                    self.compared += 1;
                    self.unequal_pairs += 1;
                }
                (None, (score <= NEAR_MAX).then_some(score), None)
            }
            Pair::Unknown(r) => {
                if counted {
                    self.unknown_pairs += 1;
                    *self.unknown_by_reason.entry(r).or_default() += 1;
                }
                (None, None, Some(r))
            }
        };
        let closed = match k_exact {
            Some(()) => self.exact.extend(i, 0.0, None),
            None => self.exact.open.take(),
        };
        self.finish_run(0, closed);
        let closed = match k_near {
            Some(s) => self.near.extend(i, s, None),
            None => self.near.open.take(),
        };
        self.finish_run(1, closed);
        let closed = match k_unknown {
            Some(r) => self.unknown.extend(i, 0.0, Some(r)),
            None => self.unknown.open.take(),
        };
        self.finish_run(3, closed);
    }

    /// Unknown pairs for the later ids `[a, b)` (frames that never came).
    fn missing(&mut self, a: usize, b: usize) {
        for i in a..b {
            self.pair(i, Pair::Unknown("missing_frame"), 0.0);
        }
    }

    /// One decoded frame, in display order: its absolute id, its motion score against the frame
    /// decoded before it (ignored after a gap) and its native samples.
    pub fn push(&mut self, id: usize, score: f32, native: Native) {
        if self.last.is_some_and(|l| id <= l) {
            return;
        }
        if self.representation.is_none() {
            self.representation = Some(representation(&native));
        }
        let expected = self.last.map_or(0, |l| l + 1);
        let gap = id != expected;
        let pair = match &self.prev {
            _ if gap => Pair::Unknown("missing_frame"),
            Some((_, p)) => compare(p, &native),
            None => Pair::Unknown("first_frame"),
        };
        if gap {
            // The later ids from the first missing frame through `id` have no previous frame.
            self.missing(expected.max(1), id + 1);
            self.flush_stutter(true);
            self.seg_base = id;
            // The recurrence index restarts in `recurrence` (the pair is unknown), once.
        } else if id > 0 {
            self.pair(id, pair, score);
        }
        // A layout change also restarts the stutter context.
        if pair == Pair::Unknown("layout_mismatch") {
            self.flush_stutter(true);
            self.seg_base = id;
        }
        self.stutter.push(if id == self.seg_base { 0.0 } else { score });
        self.drain_stutter();
        self.recurrence(id, pair, &native);
        self.last = Some(id);
        self.prev = Some((id, native));
    }

    fn recurrence(&mut self, id: usize, pair: Pair, native: &Native) {
        let collide = self.collide;
        let in_report = self.in_report(id);
        let cache_limit = self.o.cache_bytes;
        let limit = self.o.listed;
        let Some(r) = self.recur.as_mut() else { return };
        if matches!(pair, Pair::Unknown(why) if why != "first_frame") {
            r.index.clear();
            r.cache_used = 0;
            r.restarts += 1;
        }
        if pair == Pair::Exact {
            if let Some(s) = r.index.back_mut() {
                s.last = id;
            }
            return;
        }
        // A new picture segment starts at `id`.
        while r.index.front().is_some_and(|s| s.last + r.window < id) {
            let s = r.index.pop_front().unwrap();
            if let Some(b) = s.bytes {
                if Arc::strong_count(&b) == 1 {
                    r.cache_used -= b.len();
                }
            }
        }
        let (bytes, hash) = match native {
            Native::Exact { bytes, hash } => (bytes, if collide { 0 } else { hash.unwrap_or_else(|| fingerprint(bytes)) }),
            Native::Derived { bytes, .. } => {
                // Equality cannot be proven here: a fingerprint match is an unknown candidate.
                let h = fingerprint(bytes);
                let n = r.index.len();
                if in_report && r.index.iter().take(n.saturating_sub(1)).any(|s| s.hash == h) {
                    r.unknown_candidates += 1;
                }
                r.index.push_back(Seen { first: id, last: id, hash: h, bytes: None });
                return;
            }
            Native::Unavailable(_) => return,
        };
        // Candidates: every kept segment but the one just before (adjacent, known different).
        let n = r.index.len();
        let mut found: Option<(usize, Arc<Vec<u8>>)> = None;
        let mut unverifiable = false;
        for s in r.index.iter().take(n.saturating_sub(1)) {
            if s.hash != hash {
                continue;
            }
            match &s.bytes {
                Some(b) if b.as_slice() == bytes.as_slice() => {
                    found = Some((s.first, b.clone()));
                    break;
                }
                Some(_) => {} // a fingerprint collision: the bytes differ
                None => unverifiable = true,
            }
        }
        let keep = match &found {
            Some((_, b)) => Some(b.clone()),
            None if r.cache_used + bytes.len() <= cache_limit => {
                r.cache_used += bytes.len();
                Some(Arc::new(bytes.clone()))
            }
            None => None,
        };
        r.index.push_back(Seen { first: id, last: id, hash, bytes: keep });
        match found {
            Some((first, _)) if in_report => {
                r.events_total += 1;
                if r.listed.len() < limit {
                    r.listed.push((id, first));
                }
                self.emit_recurrence(id, first);
            }
            None if unverifiable && in_report => r.unknown_candidates += 1,
            _ => {}
        }
    }

    /// The pass ended at `decoded_end` (exclusive): frames after it up to `context_end` were not
    /// decoded (lost), and `context_end` below the file's end means the context stopped there.
    /// [`Collector::finish`], with the exact runs kept by [`Collector::keep_exact_runs`].
    pub fn finish_with_runs(self, context_end: usize) -> Result<(Value, Vec<(usize, usize)>)> {
        let (v, runs) = self.finish_inner(context_end)?;
        Ok((v, runs.map(|r| r.1).unwrap_or_default()))
    }

    pub fn finish(self, context_end: usize) -> Result<Value> {
        Ok(self.finish_inner(context_end)?.0)
    }

    fn finish_inner(mut self, context_end: usize) -> Result<(Value, Option<(usize, Vec<(usize, usize)>)>)> {
        let expected = self.last.map_or(0, |l| l + 1);
        let lost = expected < context_end;
        if lost {
            self.missing(expected.max(1), context_end);
        }
        self.close_pair_runs();
        // The last stretch ended (end of file, or frames lost after it), or only the context
        // stopped (a window read with lookahead: undecided candidates lie past the window).
        self.flush_stutter(lost || context_end >= self.o.frames);
        if let Some(e) = &self.io_error {
            anyhow::bail!("cannot write the repeat events: {e}");
        }
        if let Some(w) = self.o.events.as_mut() {
            w.flush().map_err(|e| anyhow::anyhow!("cannot write the repeat events: {e}"))?;
        }
        let v = self.report(context_end);
        Ok((v, self.exact_runs.take()))
    }

    fn kind_json(&self, k: &Kind, near: bool) -> Value {
        let t = |i: usize| self.o.times.get(i).copied().map(crate::motion::r9);
        json!({
            "runs_total": k.runs_total,
            "frames_total": k.frames_total,
            "runs_omitted": k.runs_total - k.listed.len() as u64,
            "runs": k.listed.iter().map(|r| {
                let mut v = json!({"frame_range": [r.start, r.end], "previous_frame": r.start - 1, "start_s": t(r.start), "end_s": t(r.end)});
                if near {
                    v["max_score"] = json!(round6(r.max_score));
                }
                if let Some(reason) = r.reason {
                    v["reason"] = json!(reason);
                }
                if r.clipped {
                    v["clipped"] = json!(true);
                }
                v
            }).collect::<Vec<_>>(),
        })
    }

    fn report(&self, context_end: usize) -> Value {
        let (a, b) = self.o.report;
        let t = |i: usize| self.o.times.get(i).copied().map(crate::motion::r9);
        let recur = match &self.recur {
            None => json!({"status": "not_requested", "note": "add --repeat-search-window <frames> to look for pictures that return"}),
            Some(r) => json!({
                "status": "searched",
                "lookback_frames": r.window,
                "searched": "within the lookback window, inside contiguous decoded stretches; no match in the window is not a whole-video result",
                "restarts": r.restarts,
                "cache_bytes_limit": self.o.cache_bytes,
                "events_total": r.events_total,
                "events_omitted": r.events_total - r.listed.len() as u64,
                "unknown_candidates": r.unknown_candidates,
                "events": r.listed.iter().map(|&(f, m)| json!({"frame": f, "matches_frame": m, "t_s": t(f), "matches_t_s": t(m)})).collect::<Vec<_>>(),
            }),
        };
        json!({
            "version": VERSION,
            "scope": self.o.scope,
            "frame_range": [a, b],
            "context_frames": [0, context_end],
            "exact_basis": EXACT_BASIS,
            "exact_representation": self.representation.clone().unwrap_or(Value::Null),
            "motion_basis": MOTION_BASIS,
            "motion_size": [self.o.motion_size.0, self.o.motion_size.1],
            "near_identical_max_score": NEAR_MAX,
            "stutter": {"median_window": STUTTER_WINDOW, "motion_floor_exclusive": 0.5, "ratio_exclusive": 0.1, "basis": "heuristic", "context": "restarts after a missing frame or a layout change"},
            "listing_limit": self.o.listed,
            "adjacent_coverage": {
                "eligible_pairs": self.eligible,
                "compared_pairs": self.compared,
                "exact_pairs": self.exact_pairs,
                "unequal_pairs": self.unequal_pairs,
                "unknown_pairs": self.unknown_pairs,
                "unknown_by_reason": self.unknown_by_reason,
            },
            "exact_adjacent": self.kind_json(&self.exact, false),
            "exact_recurrences": recur,
            "near_identical": self.kind_json(&self.near, true),
            "inferred_stutter": self.kind_json(&self.stutter_k, false),
            "unknown_pairs": self.kind_json(&self.unknown, false),
            "legacy_outputs": LEGACY_NOTE,
            "units": "frame_range [start, end) lists later frame ids (absolute display indices); previous_frame = start - 1. start_s/end_s are seconds from the first frame on the display timestamps. exact_*: decoded samples equal byte for byte; near_identical: verified unequal with motion score <= near_identical_max_score; inferred_stutter: a heuristic on motion scores, independent of the copy evidence. Totals are uncapped; lists keep the first listing_limit.",
        })
    }
}

fn round6(x: f32) -> f64 {
    (x as f64 * 1e6).round() / 1e6
}

fn representation(n: &Native) -> Value {
    let (b, status) = match n {
        Native::Exact { bytes, .. } => (Some(bytes), json!("native")),
        Native::Derived { bytes, reason } => (Some(bytes), json!(format!("derived: {reason}"))),
        Native::Unavailable(r) => (None, json!(format!("unavailable: {r}"))),
    };
    match b.filter(|b| b.len() >= HEADER) {
        None => json!({"status": status}),
        Some(b) => json!({
            "status": status,
            "width": u32::from_le_bytes(b[0..4].try_into().unwrap()),
            "height": u32::from_le_bytes(b[4..8].try_into().unwrap()),
            "layout": "planar 4:2:0",
            "bit_depth": b[8],
            "alpha": b[10] == 1,
            "range": if b[11] == 1 { "full" } else { "limited" },
            "matrix": u32::from_le_bytes(b[12..16].try_into().unwrap()),
            "metadata": "stream-level range and matrix; per-frame colour metadata, padding and timestamps are not compared",
        }),
    }
}

/// What a command was asked for: `--repeat-details`, its search window and event file.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub search_window: Option<usize>,
    /// Every event as NDJSON, written while the video is read.
    pub events: Option<std::path::PathBuf>,
}

/// What a command reads and writes besides the event file: the event file must be none of them.
#[derive(Default)]
pub struct Claims<'a> {
    /// Files the command reads (the video, a manifest, a trace).
    pub inputs: Vec<std::path::PathBuf>,
    /// Files the command writes (they may not exist yet).
    pub outputs: Vec<std::path::PathBuf>,
    /// Directories the command writes into or cleans: nothing inside them.
    pub dirs: Vec<std::path::PathBuf>,
    /// Any other name the command reads (an image sequence's files), by its normalized path.
    pub other: Option<&'a dyn Fn(&std::path::Path) -> bool>,
}

/// An absolute name for `p` with symbolic links followed, whether or not it exists yet.
pub fn normalize(p: &std::path::Path) -> std::path::PathBuf {
    let f = crate::ff::stage::followed(p);
    if let Ok(c) = f.canonicalize() {
        return c;
    }
    let abs = if f.is_absolute() { f } else { std::env::current_dir().unwrap_or_default().join(f) };
    match (abs.parent(), abs.file_name()) {
        (Some(d), Some(n)) => d.canonicalize().map(|d| d.join(n)).unwrap_or(abs),
        _ => abs,
    }
}

/// An event file being written: it replaces the destination only when the command succeeds.
pub struct Pending(Option<crate::ff::stage::Staged>);

impl Pending {
    /// Publish the events (after the command's own work and the final flush succeeded).
    pub fn commit(self) -> Result<()> {
        match self.0 {
            Some(s) => s.commit(true),
            None => Ok(()),
        }
    }
}

impl Request {
    /// Checks the settings before anything is read or written: the window, and that the event
    /// file is a writable name that is none of the command's inputs or other outputs (by
    /// identity, so a hard link, a symbolic link or another spelling is the same file). A
    /// collision is a usage error (exit status 2).
    pub fn check(&self, claims: &Claims) -> Result<()> {
        let usage = |m: String| -> anyhow::Error { crate::motion::validate::UsageError(m).into() };
        if let Some(w) = self.search_window {
            if !(1..=MAX_SEARCH_WINDOW).contains(&w) {
                return Err(usage(format!("--repeat-search-window must be 1 to {MAX_SEARCH_WINDOW} frames")));
            }
        }
        let Some(e) = &self.events else { return Ok(()) };
        let name = e.to_string_lossy();
        let same = crate::ff::stage::same_file;
        if name.is_empty()
            || crate::ff::stage::descriptor(&name).is_some()
            || same(e, std::path::Path::new("/dev/stdout"))
            || same(e, std::path::Path::new("/dev/stderr"))
        {
            return Err(usage(format!("--repeat-events {name}: give a file; standard output and error carry the report")));
        }
        if std::fs::metadata(e).is_ok_and(|m| m.is_dir()) {
            return Err(usage(format!("--repeat-events {name} is a directory")));
        }
        let n = normalize(e);
        for i in &claims.inputs {
            if same(e, i) || normalize(i) == n {
                return Err(usage(format!("--repeat-events {name} is an input of this command ({}): write the events to another file", i.display())));
            }
        }
        for o in &claims.outputs {
            if same(e, o) || normalize(o) == n {
                return Err(usage(format!("--repeat-events {name} is another output of this command ({}): write the events to another file", o.display())));
            }
        }
        for d in &claims.dirs {
            let nd = normalize(d);
            let inside = n.starts_with(&nd) || std::fs::read_dir(d).is_ok_and(|rd| rd.take(100_000).flatten().any(|x| same(e, &x.path())));
            if inside {
                return Err(usage(format!("--repeat-events {name} is inside {}, which this command writes: write the events elsewhere", d.display())));
            }
        }
        if claims.other.is_some_and(|f| f(&n)) {
            return Err(usage(format!("--repeat-events {name} is one of the files this command reads: write the events to another file")));
        }
        Ok(())
    }

    /// A collector for the later ids `report` of `src`, and the event file being written (it
    /// replaces its destination only on [`Pending::commit`]; dropped, it is removed).
    pub fn collector(&self, src: &crate::backend::VideoSource, report: (usize, usize), scope: &'static str) -> Result<(Collector, Pending)> {
        let n = src.frames();
        let (events, pending): (Option<Box<dyn Write + Send>>, Pending) = match &self.events {
            Some(p) => {
                let st = crate::ff::stage::whole(&p.to_string_lossy(), false)?;
                let f = std::fs::OpenOptions::new().write(true).open(st.path()).map_err(|e| anyhow::anyhow!("cannot write {}: {e}", p.display()))?;
                (Some(Box::new(std::io::BufWriter::new(f))), Pending(Some(st)))
            }
            None => (None, Pending(None)),
        };
        let col = Collector::new(Opts {
            report,
            frames: n,
            search_window: self.search_window,
            cache_bytes: CACHE_BYTES,
            events,
            motion_size: crate::fast::scan_size(src),
            scope,
            times: (0..=n).map(|i| crate::fast::time_of(src, i)).collect(),
            listed: LISTED,
        });
        Ok((col, pending))
    }
}

/// Sets up a video for exact comparisons: CPU decoding (a hardware decoder's pictures are not
/// the stream's samples) and the alpha plane when the stream has one.
pub fn prepare(v: &mut crate::media::decode::Video) {
    v.hwaccel = crate::media::hwdec::Request::parse(Some("none"), None).expect("none is a known hwaccel");
    v.set_alpha(true);
    // Each decoded frame waiting for the consumer now also holds its native samples: keep that
    // queue small (a 1080p frame is about 3 MB).
    v.mapped_buffer = Some(v.mapped_buffer.map_or(QUEUE_BYTES, |m| m.min(QUEUE_BYTES)));
    v.strict_queue = true;
}

/// Bytes of decoded frames (with their native samples) waiting for the consumer, at most.
pub const QUEUE_BYTES: usize = 64 << 20;

/// Legacy outputs and what they measure, added to a report that has repeat details.
pub const LEGACY_NOTE: &str = "repeated_frames, short_run_repeated_frames, repeat_runs, repeat_frames, stutters, stutter_totals and inspect repeats are heuristic motion-relative dips, not exact copies; their values and rules are unchanged";

/// Plain-text lines for a `repeat_details` object.
pub fn text(d: &Value) -> String {
    let mut s = String::new();
    let cov = &d["adjacent_coverage"];
    s += &format!(
        "  repeat details ({} frames {}..{}): {} pairs, {} compared, {} unknown\n",
        d["scope"].as_str().unwrap_or("?"),
        d["frame_range"][0],
        d["frame_range"][1],
        cov["eligible_pairs"],
        cov["compared_pairs"],
        cov["unknown_pairs"]
    );
    let line = |s: &mut String, label: &str, k: &Value| {
        let total = k["runs_total"].as_u64().unwrap_or(0);
        let ranges: Vec<String> = k["runs"].as_array().into_iter().flatten().map(|r| format!("[{},{})", r["frame_range"][0], r["frame_range"][1])).collect();
        let omitted = k["runs_omitted"].as_u64().unwrap_or(0);
        *s += &format!(
            "    {label}: {} frames in {total} runs{}{}\n",
            k["frames_total"],
            if ranges.is_empty() { String::new() } else { format!(" {}", ranges.join(" ")) },
            if omitted > 0 { format!(" (+{omitted} more)") } else { String::new() }
        );
    };
    line(&mut s, "exact adjacent copies", &d["exact_adjacent"]);
    let r = &d["exact_recurrences"];
    if r["status"] == "searched" {
        let ev: Vec<String> = r["events"].as_array().into_iter().flatten().map(|e| format!("{} returns {}", e["frame"], e["matches_frame"])).collect();
        s += &format!(
            "    exact recurrences (lookback {} frames): {}{}{}\n",
            r["lookback_frames"],
            r["events_total"],
            if ev.is_empty() { String::new() } else { format!(": {}", ev.join(", ")) },
            match r["unknown_candidates"].as_u64() {
                Some(n) if n > 0 => format!(", {n} unverified candidates"),
                _ => String::new(),
            }
        );
    } else {
        s += "    exact recurrences: not searched\n";
    }
    line(&mut s, "near-identical changes", &d["near_identical"]);
    line(&mut s, "possible stutter (heuristic)", &d["inferred_stutter"]);
    if d["unknown_pairs"]["runs_total"].as_u64().unwrap_or(0) > 0 {
        line(&mut s, "unknown pairs", &d["unknown_pairs"]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(b: &[u8]) -> Native {
        let mut v = vec![4, 0, 0, 0, 2, 0, 0, 0, 8, 1, 0, 0, 1, 0, 0, 0];
        v.extend_from_slice(b);
        Native::Exact { hash: Some(fingerprint(&v)), bytes: v }
    }

    fn collector(n: usize, window: Option<usize>) -> Collector {
        Collector::new(Opts {
            report: (0, n),
            frames: n,
            search_window: window,
            cache_bytes: CACHE_BYTES,
            events: None,
            motion_size: (4, 2),
            scope: "full",
            times: (0..=n).map(|i| i as f64 / 30.0).collect(),
            listed: LISTED,
        })
    }

    #[test]
    fn streaming_stutter_matches_the_batch_detector() {
        let mut rng = crate::util::Pcg64::new(7, 3);
        for case in 0..400 {
            let n = 1 + rng.below(90);
            let d: Vec<f32> = (0..n)
                .map(|i| match (i, rng.below(6)) {
                    (0, _) => 0.0,
                    (_, 0) => 0.0,
                    (_, 1) => (rng.f64() * 0.2) as f32,
                    (_, 2) => 0.5 + (rng.below(3) as f32) * 0.01,
                    _ => (rng.f64() * 8.0) as f32,
                })
                .collect();
            let mut s = StutterStream::new();
            for &x in &d {
                s.push(x);
            }
            s.finish();
            let want: Vec<(usize, usize)> = crate::fast::repeat_runs(&d).iter().map(|r| (r.f_start as usize, r.frames as usize)).collect();
            assert_eq!(s.out, want, "case {case}: {d:?}");
        }
    }

    #[test]
    fn stutter_thresholds_are_strict() {
        // 24 moving scores of 5.0 around one dip: median 5 > 0.5, dip < 0.5 seeds, 0.5 does not.
        for (dip, seeded) in [(0.49f32, true), (0.5, false)] {
            let mut d = vec![0.0f32];
            d.extend(std::iter::repeat_n(5.0, 12));
            d.push(dip);
            d.extend(std::iter::repeat_n(5.0, 12));
            let mut s = StutterStream::new();
            d.iter().for_each(|&x| s.push(x));
            s.finish();
            assert_eq!(!s.out.is_empty(), seeded, "{dip}");
        }
        // Median exactly 0.5 never seeds (strictly above).
        let d = [0.0f32, 0.5, 0.5, 0.0, 0.5, 0.5];
        let mut s = StutterStream::new();
        d.iter().for_each(|&x| s.push(x));
        s.finish();
        assert!(s.out.is_empty());
    }

    #[test]
    fn near_threshold_needs_proven_inequality() {
        let mut c = collector(4, None);
        c.push(0, 0.0, exact(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        c.push(1, 0.1, exact(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 11])); // unequal, M = 0.10: near
        c.push(2, 0.1000001, exact(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 12])); // above: not near
        c.push(3, 0.0, Native::Derived { bytes: exact(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 12]).bytes(), reason: "bit_depth_reduced" });
        let r = c.finish(4).unwrap();
        assert_eq!(
            r["near_identical"]["runs"],
            json!([{"frame_range": [1, 2], "previous_frame": 0, "start_s": 0.033333333, "end_s": 0.066666667, "max_score": 0.1}])
        );
        assert_eq!(r["adjacent_coverage"]["unknown_pairs"], json!(1));
        assert_eq!(r["adjacent_coverage"]["unknown_by_reason"], json!({"bit_depth_reduced": 1}));
        assert_eq!(r["exact_adjacent"]["runs_total"], json!(0));
    }

    #[test]
    fn gaps_are_never_bridged() {
        let mut c = collector(6, None);
        let a = exact(&[1; 10]);
        c.push(0, 0.0, a.clone());
        c.push(1, 0.0, a.clone());
        // Frames 2 and 3 never came; 4 equals 1 but the pairs (1,2), (2,3), (3,4) are unknown.
        c.push(4, 0.0, a.clone());
        c.push(5, 0.0, a);
        let r = c.finish(6).unwrap();
        assert_eq!(
            r["exact_adjacent"]["runs"].as_array().unwrap().iter().map(|x| x["frame_range"].clone()).collect::<Vec<_>>(),
            [json!([1, 2]), json!([5, 6])]
        );
        assert_eq!(r["unknown_pairs"]["runs"][0]["frame_range"], json!([2, 5]));
        assert_eq!(r["unknown_pairs"]["runs"][0]["reason"], json!("missing_frame"));
        assert_eq!(r["adjacent_coverage"]["eligible_pairs"], json!(5));
        assert_eq!(r["adjacent_coverage"]["unknown_pairs"], json!(3));
    }

    /// One stretch of missing frames restarts the recurrence search once.
    #[test]
    fn a_gap_restarts_the_search_once() {
        let mut c = collector(6, Some(8));
        for i in [0usize, 1, 2, 4, 5] {
            c.push(i, 5.0, exact(&[i as u8; 8]));
        }
        let r = c.finish(6).unwrap();
        assert_eq!(r["exact_recurrences"]["restarts"], json!(1));
    }

    #[test]
    fn recurrences_need_bytes_not_only_fingerprints() {
        let pics: Vec<Native> = [1u8, 2, 3, 1, 1, 4, 2].iter().map(|&k| exact(&[k; 12])).collect();
        for collide in [false, true] {
            let mut c = collector(pics.len(), Some(10));
            c.collide = collide;
            for (i, p) in pics.iter().enumerate() {
                c.push(i, 5.0, p.clone());
            }
            let r = c.finish(pics.len()).unwrap();
            let ev = &r["exact_recurrences"];
            assert_eq!(ev["events_total"], json!(2), "collide {collide}: {ev}");
            assert_eq!(ev["events"][0]["frame"], json!(3));
            assert_eq!(ev["events"][0]["matches_frame"], json!(0));
            assert_eq!(ev["events"][1]["frame"], json!(6));
            assert_eq!(ev["events"][1]["matches_frame"], json!(1));
            assert_eq!(r["exact_adjacent"]["runs"][0]["frame_range"], json!([4, 5]));
        }
        // A window too short to reach the first picture finds nothing.
        let mut c = collector(pics.len(), Some(2));
        for (i, p) in pics.iter().enumerate() {
            c.push(i, 5.0, p.clone());
        }
        let r = c.finish(pics.len()).unwrap();
        assert_eq!(r["exact_recurrences"]["events_total"], json!(0));
    }

    #[test]
    fn totals_are_uncapped_and_lists_chronological() {
        let n = 3 * 30;
        let mut c = collector(n, None);
        for i in 0..n {
            // Pictures change every third frame and repeat twice: 29 exact runs of 2 frames.
            c.push(i, 5.0, exact(&[(i / 3) as u8; 8]));
        }
        let r = c.finish(n).unwrap();
        let e = &r["exact_adjacent"];
        assert_eq!((e["runs_total"].clone(), e["frames_total"].clone(), e["runs_omitted"].clone()), (json!(30), json!(60), json!(10)));
        let starts: Vec<u64> = e["runs"].as_array().unwrap().iter().map(|x| x["frame_range"][0].as_u64().unwrap()).collect();
        assert_eq!(starts.len(), LISTED);
        assert!(starts.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn a_window_reports_absolute_ids_and_clips() {
        let n = 20;
        let mut c = Collector::new(Opts {
            report: (10, 15),
            frames: n,
            search_window: None,
            cache_bytes: CACHE_BYTES,
            events: None,
            motion_size: (4, 2),
            scope: "window",
            times: (0..=n).map(|i| i as f64).collect(),
            listed: LISTED,
        });
        for i in 0..n {
            c.push(i, 5.0, exact(&[if (8..13).contains(&i) { 9 } else { i as u8 }; 8]));
        }
        let r = c.finish(n).unwrap();
        assert_eq!(r["adjacent_coverage"]["eligible_pairs"], json!(5));
        assert_eq!(r["exact_adjacent"]["runs"], json!([{"frame_range": [10, 13], "previous_frame": 9, "start_s": 10.0, "end_s": 13.0, "clipped": true}]));
    }

    /// 10-bit samples that differ only in their two low bits are unequal natively, equal once
    /// rounded to 8 bits; row padding never matters.
    #[test]
    fn high_bit_depth_low_bits_and_padding() {
        use crate::media::frame::{Hi, Planes};
        let (w, h) = (4usize, 2usize);
        let view = |y: &[u16], stride: usize| {
            let u = vec![512u16; 2 * stride];
            let v = u.clone();
            let hi = Hi { y, u: &u, v: &v, sy: stride, suv: stride, depth: 10 };
            let p = Planes { w, h, y: &[], u: &[], v: &[], sy: stride, suv: stride, a: None, hi: Some(hi) };
            native_of(&NativeView { planes: p, derived: None, full_range: false, matrix: 1, bit_depth: 10 }, true)
        };
        let a: Vec<u16> = vec![400, 401, 402, 403, 404, 405, 406, 407];
        let mut b = a.clone();
        b[4] += 1; // 404 -> 405: the same 8-bit value (101)
        assert_eq!((a[4] + 2) >> 2, (b[4] + 2) >> 2);
        assert_eq!(compare(&view(&a, 4), &view(&b, 4)), Pair::Unequal);
        // The same samples with a padded stride are equal.
        let pad = |x: &[u16]| -> Vec<u16> { x.chunks(4).flat_map(|r| r.iter().copied().chain([9, 9])).collect() };
        assert_eq!(compare(&view(&a, 4), &view(&pad(&a), 6)), Pair::Exact);
        // A derived (converted) view proves inequality only.
        let derived = |n: Native| match n {
            Native::Exact { bytes, .. } => Native::Derived { bytes, reason: "bit_depth_reduced" },
            x => x,
        };
        assert_eq!(compare(&derived(view(&a, 4)), &view(&a, 4)), Pair::Unknown("bit_depth_reduced"));
        assert_eq!(compare(&derived(view(&a, 4)), &view(&b, 4)), Pair::Unequal);
    }

    /// A long stream keeps bounded state: 25 scores, 20 rows per kind, one previous picture.
    #[test]
    fn long_streams_stay_bounded() {
        let n = 200_000;
        let mut c = collector(n, Some(64));
        for i in 0..n {
            // A copy every third frame, a return every 50th, moving scores with dips.
            let k = if i % 3 == 2 {
                i - 1
            } else if i % 50 == 49 {
                i - 40
            } else {
                i
            };
            c.push(i, if i % 3 == 2 { 0.0 } else { 5.0 }, exact(&(k as u64).to_le_bytes()));
            assert!(c.stutter.ring.len() <= STUTTER_WINDOW);
            assert!(c.recur.as_ref().unwrap().index.len() <= 65);
        }
        let r = c.finish(n).unwrap();
        for k in ["exact_adjacent", "near_identical", "inferred_stutter", "unknown_pairs"] {
            assert!(r[k]["runs"].as_array().unwrap().len() <= LISTED, "{k}");
        }
        assert!(r["exact_adjacent"]["runs_total"].as_u64().unwrap() > 60_000);
        assert!(r["exact_recurrences"]["events"].as_array().unwrap().len() <= LISTED);
        assert!(r.to_string().len() < 64 << 10);
    }

    impl Native {
        fn bytes(&self) -> Vec<u8> {
            match self {
                Native::Exact { bytes, .. } | Native::Derived { bytes, .. } => bytes.clone(),
                Native::Unavailable(_) => vec![],
            }
        }
    }
}
