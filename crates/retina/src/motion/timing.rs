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

/// One presented frame.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameTime {
    /// Index in presentation order (0 is the first frame shown).
    pub pos: usize,
    /// Index in decode order (the sample in the file).
    pub sample: usize,
    /// Composition timestamp as stored, in the time base (before any edit list).
    pub cts: i64,
    /// Presentation time on the track's timeline (edit list applied), seconds.
    pub pts_s: f64,
    /// Sample duration as stored, in the time base.
    pub dur: u32,
    pub key: bool,
}

impl FrameTime {
    /// Presentation time in ticks of the time base (the `pts` ffprobe prints for the packet).
    pub fn pts(&self, timescale: u32) -> i64 {
        (self.pts_s * timescale as f64).round() as i64
    }
}

/// The timing facts of a video track.
#[derive(Debug, Clone)]
pub struct VideoTiming {
    pub container: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// Ticks per second of the stored timestamps (`time_base` is 1/timescale).
    pub timescale: u32,
    pub edit_list: bool,
    pub frames: Vec<FrameTime>,
    /// Samples decoded but never shown (hidden by the container or by the edit list).
    pub hidden: usize,
}

/// Reads the video track's timestamps (MP4, MOV, Matroska, WebM). No picture is decoded.
pub fn video(path: &Path) -> Result<VideoTiming> {
    let m = Mp4::open(path)?;
    let t = m.tracks.iter().find(|t| t.kind == Kind::Video && !t.samples.is_empty()).ok_or_else(|| anyhow!("{} has no video track", path.display()))?;
    let pres = mp4::presentation(t, m.movie_timescale);
    let mut order: Vec<(f64, usize)> = pres.iter().enumerate().filter_map(|(i, p)| p.map(|p| (p, i))).collect();
    // The same order `retina inspect` numbers frames in.
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let hidden = t.samples.len() - order.len();
    let e = t.entry();
    Ok(VideoTiming {
        container: if m.container == "mp4" { "mp4".into() } else { m.container.clone() },
        codec: t.codec().to_string(),
        width: e.display_width(),
        height: e.height as u32,
        timescale: t.timescale.max(1),
        edit_list: !t.edits.is_empty(),
        frames: order
            .iter()
            .enumerate()
            .map(|(pos, &(p, s))| {
                let sm = &t.samples[s];
                FrameTime { pos, sample: s, cts: sm.cts, pts_s: p, dur: sm.duration, key: sm.sync }
            })
            .collect(),
        hidden,
    })
}

impl VideoTiming {
    /// The report: time base, first and last times, interval histogram, and (on request) every
    /// frame's timestamps.
    pub fn report(&self, timeline: bool) -> Value {
        let tb = self.timescale as f64;
        let n = self.frames.len();
        // Intervals between presented frames, in ticks of the time base.
        let mut hist: BTreeMap<i64, u64> = BTreeMap::new();
        for w in self.frames.windows(2) {
            let d = ((w[1].pts_s - w[0].pts_s) * tb).round() as i64;
            *hist.entry(d).or_default() += 1;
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
        let end_s = last.map(|l| l.pts_s + l.dur as f64 / tb);
        let mut v = json!({
            "kind": "video",
            "container": self.container,
            "codec": self.codec,
            "width": self.width,
            "height": self.height,
            "time_base": format!("1/{}", self.timescale),
            "time_base_note": if self.container == "mp4" { Value::Null } else { json!("Matroska times are nanoseconds in the file; Retina's reader keeps them as 1/90000 ticks") },
            "edit_list": self.edit_list,
            "frames": n,
            "hidden_samples": self.hidden,
            "first_pts": first.map(|f| f.pts(self.timescale)),
            "first_pts_s": first.map(|f| super::r9(f.pts_s)),
            "first_cts": first.map(|f| f.cts),
            "last_pts_s": last.map(|f| super::r9(f.pts_s)),
            "end_s": end_s.map(super::r9),
            "intervals": {
                "constant": constant,
                "min_s": min.map(|d| super::r9(d as f64 / tb)),
                "max_s": max.map(|d| super::r9(d as f64 / tb)),
                "distinct": hist.len(),
                "most_common": top[..listed].iter().map(|&(d, c)| json!({"ticks": d, "s": super::r9(d as f64 / tb), "count": c})).collect::<Vec<_>>(),
            },
            "position_note": "pos is the frame's index in presentation order (retina inspect --frame); it is not an engine frame id",
        });
        if timeline {
            v["timeline"] = Value::Array(
                self.frames.iter().map(|f| json!({"pos": f.pos, "sample": f.sample, "pts": f.pts(self.timescale), "pts_s": super::r9(f.pts_s), "cts": f.cts, "dur": f.dur, "key": f.key})).collect(),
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
