//! Media timing ingestion: the presentation timestamps a recording actually carries, in its own
//! time base, with nothing resampled. A video position (`pos`) is the frame's index in
//! presentation order, the numbering `retina inspect --frame` uses; it is never an engine frame
//! id. Variable frame spacing and a nonzero first timestamp are kept as they are.
//!
//! This stage only reads timestamps: it does not decode pictures, align clocks or judge gaps.

use super::paths::Pattern;
use crate::media::mp4::{self, Kind, Mp4};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// One presented frame. Times are integers in the track's own time base.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameTime {
    /// Index in presentation order (0 is the first frame shown).
    pub pos: usize,
    /// Index in decode order (the sample in the file).
    pub sample: usize,
    /// Presentation time on the track's timeline (edit list applied), ticks: the `pts` ffprobe
    /// prints for this frame's packet.
    pub pts: i64,
    /// Composition time as stored, ticks (before an MP4 edit list; a Matroska block timestamp).
    pub cts: i64,
    /// Presentation time, seconds.
    pub pts_s: f64,
    /// Duration as stored, ticks.
    pub dur: i64,
    pub key: bool,
}

/// The timing facts of a video track.
#[derive(Debug, Clone)]
pub struct VideoTiming {
    pub container: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// The time base, `num/den` seconds per tick, in lowest terms: 1/timescale for MP4 and MOV,
    /// TimestampScale/10^9 for Matroska and WebM.
    pub tb: (u64, u64),
    /// Matroska TimestampScale, nanoseconds per tick.
    pub timestamp_scale_ns: Option<u64>,
    pub edit_list: bool,
    pub frames: Vec<FrameTime>,
    /// Samples decoded but never shown (hidden by the container or by the edit list).
    pub hidden: usize,
    /// Matroska DefaultDuration, nanoseconds.
    pub default_ns: Option<u64>,
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a.max(1)
    } else {
        gcd(b, a % b)
    }
}

/// Reads the video track's timestamps (MP4, MOV, Matroska, WebM). No picture is decoded.
///
/// MP4 and MOV keep the track's timescale; a frame's `pts` has the edit list applied, as ffprobe
/// prints it. Matroska and WebM keep the file's TimestampScale ticks: Retina's demuxer rounds
/// them to 1/90000 for the other commands, which this report does not use.
pub fn video(path: &Path) -> Result<VideoTiming> {
    let m = Mp4::open(path)?;
    let t = m.tracks.iter().find(|t| t.kind == Kind::Video && !t.samples.is_empty()).ok_or_else(|| anyhow!("{} has no video track", path.display()))?;
    let e = t.entry();
    let container = if m.container == "mp4" { "mp4".to_string() } else { m.container.clone() };
    let native = t.native.as_ref().filter(|n| n.pts.len() == t.samples.len() && n.dur.len() == t.samples.len());
    let (frames, tb, scale, hidden) = match native {
        Some(n) => {
            // Presentation order on the stored clock: hidden blocks are not shown, ties keep the
            // file order. Matroska video has no edit list.
            let mut order: Vec<usize> = (0..t.samples.len()).filter(|&i| !t.samples[i].hidden).collect();
            order.sort_by_key(|&i| (n.pts[i], i));
            let g = gcd(n.ns_per_tick, 1_000_000_000);
            let tb = (n.ns_per_tick / g, 1_000_000_000 / g);
            let frames = order
                .iter()
                .enumerate()
                .map(|(pos, &s)| FrameTime {
                    pos,
                    sample: s,
                    pts: n.pts[s],
                    cts: n.pts[s],
                    pts_s: (n.pts[s] as i128 * n.ns_per_tick as i128) as f64 / 1e9,
                    dur: n.dur[s],
                    key: t.samples[s].sync,
                })
                .collect::<Vec<_>>();
            let hidden = t.samples.len() - frames.len();
            (frames, tb, Some(n.ns_per_tick), hidden)
        }
        None => {
            let pres = mp4::presentation(t, m.movie_timescale);
            let mut order: Vec<(f64, usize)> = pres.iter().enumerate().filter_map(|(i, p)| p.map(|p| (p, i))).collect();
            // The same order `retina inspect` numbers frames in.
            order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let ts = t.timescale.max(1);
            let frames = order
                .iter()
                .enumerate()
                .map(|(pos, &(p, s))| {
                    let sm = &t.samples[s];
                    FrameTime { pos, sample: s, pts: (p * ts as f64).round() as i64, cts: sm.cts, pts_s: p, dur: sm.duration as i64, key: sm.sync }
                })
                .collect::<Vec<_>>();
            let hidden = t.samples.len() - frames.len();
            (frames, (1, ts as u64), None, hidden)
        }
    };
    Ok(VideoTiming {
        container,
        codec: t.codec().to_string(),
        width: e.display_width(),
        height: e.height as u32,
        tb,
        timestamp_scale_ns: scale,
        edit_list: !t.edits.is_empty(),
        frames,
        hidden,
        default_ns: native.and_then(|n| n.default_ns),
    })
}

impl VideoTiming {
    /// Seconds of `ticks` in the time base.
    pub fn secs(&self, ticks: i64) -> f64 {
        (ticks as i128 * self.tb.0 as i128) as f64 / self.tb.1 as f64
    }

    /// The report: time base, first and last times, interval histogram, and (on request) every
    /// frame's timestamps. Every tick count is in `time_base`.
    pub fn report(&self, timeline: bool) -> Value {
        let n = self.frames.len();
        // Intervals between presented frames, in ticks of the time base. Spacing is constant
        // when the intervals differ by at most one tick: a clock that cannot hold the frame
        // period exactly (33 and 34 ms for 30 fps at 1 ms) rounds each time to the tick.
        let mut hist: BTreeMap<i64, u64> = BTreeMap::new();
        for w in self.frames.windows(2) {
            *hist.entry(w[1].pts - w[0].pts).or_default() += 1;
        }
        let (min, max) = (hist.keys().next().copied(), hist.keys().next_back().copied());
        let constant = match (min, max) {
            (Some(a), Some(b)) => Some(b - a <= 1),
            _ => None,
        };
        let mut top: Vec<(i64, u64)> = hist.iter().map(|(&k, &v)| (k, v)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let listed = top.len().min(16);
        let first = self.frames.first();
        let last = self.frames.last();
        let end_s = last.map(|l| self.secs(l.pts + l.dur));
        let mut v = json!({
            "kind": "video",
            "container": self.container,
            "codec": self.codec,
            "width": self.width,
            "height": self.height,
            "time_base": format!("{}/{}", self.tb.0, self.tb.1),
            "timestamp_scale_ns": self.timestamp_scale_ns,
            "time_base_note": if self.timestamp_scale_ns.is_some() {
                json!("Matroska block timestamps in the file's TimestampScale ticks; durations are BlockDuration, DefaultDuration or the time to the next frame, rounded to the tick")
            } else {
                Value::Null
            },
            "edit_list": self.edit_list,
            "frames": n,
            "hidden_samples": self.hidden,
            "first_pts": first.map(|f| f.pts),
            "first_pts_s": first.map(|f| super::r9(f.pts_s)),
            "first_cts": first.map(|f| f.cts),
            "last_pts": last.map(|f| f.pts),
            "last_pts_s": last.map(|f| super::r9(f.pts_s)),
            "end_s": end_s.map(super::r9),
            "intervals": {
                "constant": constant,
                "tolerance_ticks": 1,
                "min_ticks": min,
                "max_ticks": max,
                "min_s": min.map(|d| super::r9(self.secs(d))),
                "max_s": max.map(|d| super::r9(self.secs(d))),
                "distinct": hist.len(),
                "most_common": top[..listed].iter().map(|&(d, c)| json!({"ticks": d, "s": super::r9(self.secs(d)), "count": c})).collect::<Vec<_>>(),
            },
            "position_note": "pos is the frame's index in presentation order (retina inspect --frame); it is not an engine frame id",
        });
        if timeline {
            v["timeline"] = Value::Array(
                self.frames
                    .iter()
                    .map(|f| json!({"pos": f.pos, "sample": f.sample, "pts": f.pts, "pts_s": super::r9(f.pts_s), "cts": f.cts, "dur": f.dur, "key": f.key}))
                    .collect(),
            );
        }
        v
    }
}

/// Most files listed in an image sequence's directory.
pub const MAX_SEQUENCE_FILES: usize = 1_000_000;

/// An image sequence: the frame numbers present, in order. Numbers are the files' own; a missing
/// number stays missing (a dropped output keeps its place).
#[derive(Debug, Clone)]
pub struct Sequence {
    pub numbers: Vec<u64>,
}

/// Lists the files of `dir` that match `p`. Nothing is opened or decoded.
pub fn sequence(dir: &Path, p: &Pattern) -> Result<Sequence> {
    let mut numbers = vec![];
    for (i, e) in std::fs::read_dir(dir)?.enumerate() {
        if i >= MAX_SEQUENCE_FILES {
            return Err(anyhow!("the image sequence directory has more than {MAX_SEQUENCE_FILES} entries"));
        }
        let e = e?;
        let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
        if let Some(n) = p.number(&name) {
            // Symbolic links and directories are not frames.
            if e.file_type().is_ok_and(|t| t.is_file()) {
                numbers.push(n);
            }
        }
    }
    numbers.sort_unstable();
    numbers.dedup();
    Ok(Sequence { numbers })
}

impl Sequence {
    /// The report. With a fixed step, frame number n is at n x step seconds (declared, not
    /// measured); without one the sequence has no time base.
    pub fn report(&self, step: Option<(u64, u64)>, timeline: bool) -> Value {
        let mut missing = vec![];
        for w in self.numbers.windows(2) {
            if w[1] > w[0] + 1 {
                missing.push(json!([w[0] + 1, w[1]]));
            }
        }
        let step_s = step.map(|(n, d)| n as f64 / d as f64);
        let mut v = json!({
            "kind": "image_sequence",
            "frames": self.numbers.len(),
            "first_number": self.numbers.first(),
            "last_number": self.numbers.last(),
            "missing_numbers": missing,
            "time_base": step.map(|(n, d)| format!("{n}/{d}")),
            "time_base_source": if step.is_some() { "manifest_step" } else { "none" },
            "first_pts_s": step_s.and_then(|s| self.numbers.first().map(|&n| super::r9(n as f64 * s))),
            "last_pts_s": step_s.and_then(|s| self.numbers.last().map(|&n| super::r9(n as f64 * s))),
            "position_note": "file numbers are the sequence's own; a missing number is a dropped output, kept as a gap",
        });
        if timeline {
            v["timeline"] = Value::Array(
                self.numbers.iter().enumerate().map(|(pos, &n)| json!({"pos": pos, "number": n, "pts_s": step_s.map(|s| super::r9(n as f64 * s))})).collect(),
            );
        }
        v
    }
}
