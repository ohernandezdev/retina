//! What the `retina` binary does besides `analyze` ([`crate::digest`]): `inspect`, `sheet`,
//! `info`, and the pieces they share (indexes, export, argument parsing).

use crate::backend::{ComputeBackend, ExportRequest, VideoSource};
use crate::cpu::CpuBackend;
use crate::fast;
use crate::profile::Profile;
use crate::sheet::{self, Tile};
use crate::util::Rect;
use crate::video;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub use crate::digest::{analyze, analyze_brief, analyze_text, auto_budget, default_budget, AnalyzeOpts};

pub const MIN_BUDGET: u32 = 800;
/// Spans of silence and of sound listed in a manifest; the rest are counted.
pub const MANIFEST_AUDIO_SPANS: usize = 8;
/// Longest edge of an exported image.
pub const MAX_IMAGE_EDGE: u32 = 8000;
/// Most frames one `inspect` writes as images.
pub const MAX_INSPECT_FRAMES: usize = 240;
/// Times are printed to the millisecond. A time given by a caller that is within half a
/// millisecond of a frame's start means that frame, so every printed time selects the frame
/// it was printed for (as long as frames are more than a millisecond apart; frame numbers
/// are exact whatever the spacing).
pub const TIME_SNAP_S: f64 = 0.0005;

/// Index of the frame shown at `t` seconds after the first frame, for a time a caller typed
/// or copied from Retina's output: see [`TIME_SNAP_S`].
pub fn frame_at(src: &VideoSource, t: f64) -> u32 {
    let target = src.pts[0] + t;
    src.pts.partition_point(|&p| p <= target + TIME_SNAP_S + 1e-6).saturating_sub(1) as u32
}

/// `"120..180"` to `(120, 180)`: frames 120 to 179, the end excluded.
pub fn parse_frames(s: &str) -> Result<(u32, u32)> {
    let (a, b) = s.split_once("..").context("--frames must look like 120..180 (frame numbers, the end excluded)")?;
    let (a, b): (u32, u32) =
        (a.trim().parse().ok().context("--frames start is not a frame number")?, b.trim().parse().ok().context("--frames end is not a frame number")?);
    if b <= a {
        bail!("--frames needs start < end (the end is excluded)");
    }
    Ok((a, b))
}

/// A half-open frame range, checked against the video. Frame numbers stay frame numbers all
/// the way to the decoder: they are never turned into a time and looked up again, so they
/// select the same frames however close together the frames are.
fn frames_range(src: &VideoSource, (a, b): (u32, u32)) -> Result<(u32, u32)> {
    let n = src.frames() as u32;
    if a >= b || b > n {
        bail!("--frames {a}..{b} is outside the video (frames 0 to {}; the end is excluded, so at most ..{n})", n.saturating_sub(1));
    }
    Ok((a, b))
}

/// The frames of the time window `[a, b)`, as a half-open frame range. The window is
/// half-open like every range Retina prints or takes (`frame_range`, `--frames`, an event's
/// `start_s`/`end_s`, `trim --start/--end`): it starts with the frame on screen at `a` and
/// ends before the frame that starts at `b`. A window that would hold no frame (`a..a`) is
/// the one frame on screen at `a`. Times are matched as [`frame_at`] does.
pub fn window_range(src: &VideoSource, a: f64, b: f64) -> (u32, u32) {
    let fa = frame_at(src, a);
    let end = src.pts.partition_point(|&p| p < src.pts[0] + b - TIME_SNAP_S - 1e-6) as u32;
    (fa, end.max(fa + 1))
}

/// Where a half-open frame range ends, in seconds from the first frame: the start of frame
/// `end`, or the end of the video.
fn end_secs(src: &VideoSource, end: u32) -> f64 {
    if (end as usize) < src.frames() {
        secs_of(src, end)
    } else {
        duration_s(src)
    }
}

fn secs_of(src: &VideoSource, f: u32) -> f64 {
    (fast::time_of(src, (f as usize).min(src.frames().saturating_sub(1))) * 1000.0).round() / 1000.0
}

pub fn duration_s(src: &VideoSource) -> f64 {
    (fast::time_of(src, src.frames()) * 1000.).round() / 1000.
}

pub(crate) fn xywh(r: &Rect) -> [i32; 4] {
    [r.x0, r.y0, r.w(), r.h()]
}

pub(crate) fn place(r: &Rect, w: u32, h: u32) -> String {
    let (cx, cy) = r.center();
    let col = ["left", "center", "right"][((cx / w.max(1) as f64 * 3.0) as usize).min(2)];
    let row = ["top", "middle", "bottom"][((cy / h.max(1) as f64 * 3.0) as usize).min(2)];
    if row == "middle" && col == "center" {
        "center".into()
    } else {
        format!("{row}-{col}")
    }
}

/// JSON is dense in digits, quotes and brackets, which tokenise worse than prose: three
/// characters per token, not the usual three and a half to four.
const CHARS_PER_TOKEN: f64 = 3.0;

pub(crate) fn text_tokens(v: &Value) -> u32 {
    (v.to_string().len() as f64 / CHARS_PER_TOKEN).ceil() as u32
}

/// Cost of the blind alternative: one whole frame per second.
pub fn ffmpeg_1fps_tokens(src: &VideoSource, cost: Profile) -> (u64, u64) {
    let n = (duration_s(src).ceil() as u64).max(1);
    (n, n * cost.deliver(src.width, src.height).2 as u64)
}

/// JSON with one top-level key per line and one array element per line: readable, and no more
/// tokens than the compact form.
fn compact_lines(v: &Value) -> String {
    let Some(obj) = v.as_object() else { return v.to_string() };
    let mut s = String::from("{\n");
    for (n, (k, val)) in obj.iter().enumerate() {
        s += &format!("{}:", Value::from(k.as_str()));
        match val.as_array() {
            Some(a) if !a.is_empty() && a.iter().all(|x| x.is_object()) => {
                s += "[\n";
                for (i, x) in a.iter().enumerate() {
                    s += &format!("{x}{}\n", if i + 1 < a.len() { "," } else { "" });
                }
                s += "]";
            }
            _ => s += &val.to_string(),
        }
        s += if n + 1 < obj.len() { ",\n" } else { "\n" };
    }
    s + "}\n"
}

/// Remove the images a previous run listed in `<dir>/<index>`, so stale files cannot be
/// mistaken for results. Only regular `.png` files strictly inside `dir` are touched; symlinks
/// at the index or at any listed image are never followed or removed.
fn clean_previous(dir: &Path, index: &str) {
    let prev_path = dir.join(index);
    let Ok(meta) = std::fs::symlink_metadata(&prev_path) else { return };
    if !meta.file_type().is_file() {
        return;
    }
    let Ok(bytes) = std::fs::read(&prev_path) else { return };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return };
    for (written, name) in [(v["coverage"]["file"] == "gaps.json", "gaps.json"), (v["shots_file"] == "shots.json", "shots.json")] {
        let file = dir.join(name);
        if index == "manifest.json" && written && std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(file);
        }
    }
    for i in v["images"].as_array().into_iter().flatten().chain(v["sheets"].as_array().into_iter().flatten()).chain(v.get("brief_preview")) {
        let name = if let Some(raw) = i["file"].as_str() {
            let p = Path::new(raw);
            let mut comps = p.components();
            match (comps.next(), comps.next()) {
                (Some(std::path::Component::Normal(n)), None) => Some(n),
                _ => None,
            }
        } else if let Some(raw) = i["path"].as_str() {
            let p = Path::new(raw);
            (p.parent() == Some(dir)).then(|| p.file_name()).flatten()
        } else {
            None
        };
        if let Some(name) = name {
            if Path::new(name).extension().is_some_and(|e| e == "png") {
                let target = dir.join(name);
                if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_file()) {
                    let _ = std::fs::remove_file(&target);
                }
            }
        }
    }
}

/// Write an index so that a reader never sees half of it: a new, exclusively created temporary
/// file, then a rename over the index (a symlink planted at either name is never followed).
pub(crate) fn write_index(dir: &Path, name: &str, v: &Value) -> Result<()> {
    let dest = dir.join(name);
    crate::media::write_new(&dest, compact_lines(v).as_bytes()).with_context(|| format!("write {}", dest.display()))
}

/// Remove the previous run's images and its index before anything new is written. If the run
/// then fails, the directory holds no index, rather than an old one that points at files
/// which are gone or replaced.
pub(crate) fn start_clean(dir: &Path, index: &str) {
    clean_previous(dir, index);
    let prev_path = dir.join(index);
    if std::fs::symlink_metadata(&prev_path).is_ok_and(|m| m.file_type().is_file()) {
        let _ = std::fs::remove_file(&prev_path);
    }
}

/// Make the packet table agree with what the decoder delivered. They differ on damaged or
/// unusual files; the decoded frames are the video.
pub(crate) fn reconcile(src: &mut VideoSource, decoded: usize) -> Option<String> {
    let listed = src.frames();
    if decoded == listed || decoded == 0 {
        return None;
    }
    src.end_s = None;
    src.pts.truncate(decoded);
    src.key.truncate(decoded);
    while src.pts.len() < decoded {
        src.pts.push(src.pts[src.pts.len() - 1] + 1.0 / src.fps);
        src.key.push(false);
    }
    Some(format!("The container lists {listed} frames but {decoded} were decoded; times near the end may be off by a frame or two."))
}

pub(crate) fn absolute(dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    dir.canonicalize().with_context(|| format!("resolve {}", dir.display()))
}

/// Fetch, crop, scale and write images, a few source frames at a time to bound memory.
pub(crate) fn export(src: &VideoSource, reqs: &[ExportRequest], paths: &[PathBuf]) -> Result<()> {
    // Requests are in time order; a chunk holds at most 8 distinct native frames. Chunks are
    // decoded concurrently: each one decodes from its own key frame.
    let mut chunks: Vec<(usize, usize)> = vec![];
    let mut start = 0;
    while start < reqs.len() {
        let mut end = start;
        let mut distinct: Vec<u32> = vec![];
        while end < reqs.len() {
            if !distinct.contains(&reqs[end].frame) {
                if distinct.len() == 8 {
                    break;
                }
                distinct.push(reqs[end].frame);
            }
            end += 1;
        }
        chunks.push((start, end));
        start = end;
    }
    // At most four chunks at a time keeps memory bounded on 4K sources.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
    pool.install(|| {
        chunks.par_iter().with_max_len(1).try_for_each(|&(start, end)| -> Result<()> {
            let imgs = CpuBackend.export(src, &reqs[start..end])?;
            imgs.par_iter().zip(&paths[start..end]).try_for_each(|(img, p)| img.write_png(p))
        })
    })
}

// ---- inspect ----

pub struct InspectOpts {
    pub video: PathBuf,
    pub out: PathBuf,
    /// Seconds from the first frame.
    pub at: Option<f64>,
    pub window: Option<(f64, f64)>,
    /// A frame number (as printed in `frame` fields), instead of `at`.
    pub at_frame: Option<u32>,
    /// Frame numbers `[start, end)` (as printed in `frames` fields), instead of `window`.
    pub frames: Option<(u32, u32)>,
    /// x, y, width, height in source pixels.
    pub crop: Option<[i32; 4]>,
    pub scale: f64,
    pub max_frames: usize,
    pub cost: Profile,
    /// Measure every frame of the window and write no image.
    pub stats_only: bool,
    /// How many frames the statistics single out.
    pub top: usize,
    /// Include the per-frame columns in the statistics.
    pub per_frame: bool,
    /// `--repeat-details` (with `stats_only`).
    pub repeat: Option<crate::repeats::Request>,
}

/// `"1.5..2.25"` to `(1.5, 2.25)`.
pub fn parse_window(s: &str) -> Result<(f64, f64)> {
    let (a, b) = s.split_once("..").context("--window must look like 1.5..2.25 (seconds)")?;
    let (a, b): (f64, f64) = (a.trim().parse().context("--window start is not a number")?, b.trim().parse().context("--window end is not a number")?);
    if !(a.is_finite() && b.is_finite()) || a < 0.0 || b < a {
        bail!("--window needs 0 <= start <= end");
    }
    Ok((a, b))
}

/// `"x,y,w,h"` to `[x, y, w, h]`.
pub fn parse_crop(s: &str) -> Result<[i32; 4]> {
    let v: Vec<i32> =
        s.split(',').map(|p| p.trim().parse::<i32>()).collect::<Result<_, _>>().ok().context("--crop must be x,y,width,height in whole pixels")?;
    if v.len() != 4 || v[2] <= 0 || v[3] <= 0 {
        bail!("--crop must be x,y,width,height with a positive width and height");
    }
    Ok([v[0], v[1], v[2], v[3]])
}

fn region_of(src: &VideoSource, crop: Option<[i32; 4]>) -> Result<Option<Rect>> {
    match crop {
        Some([x, y, w, h]) => {
            let r = Rect::new(x, y, x.saturating_add(w), y.saturating_add(h)).clamp(src.width as i32, src.height as i32);
            if r.area() == 0 {
                bail!("--crop {x},{y},{w},{h} is outside the {}x{} frame", src.width, src.height);
            }
            Ok(Some(r))
        }
        None => Ok(None),
    }
}

/// Up to `n` frames of `[a, b]` seconds, evenly spaced in time, first and last included.
/// Even in time and not in frame index: a variable-frame-rate recording has most of its
/// frames where most happens.
pub fn sample_times(src: &VideoSource, a: f64, b: f64, n: usize) -> Vec<u32> {
    sample_range(src, (frame_at(src, a), frame_at(src, b) + 1), (a, b), n)
}

/// Up to `n` frames of the frame range `[fa, end)`, evenly spaced in time between `a` and `b`
/// seconds, the first and the last frame of the range included. Only frames of the range are
/// returned, whatever the times say.
pub fn sample_range(src: &VideoSource, (fa, end): (u32, u32), (a, b): (f64, f64), n: usize) -> Vec<u32> {
    let fb = end.saturating_sub(1).max(fa);
    let mut frames: Vec<u32> = if ((fb - fa) as usize) < n {
        (fa..=fb).collect()
    } else if n == 1 {
        vec![fa]
    } else {
        (0..n)
            .map(|k| match k {
                0 => fa,
                k if k == n - 1 => fb,
                k => frame_at(src, a + (b - a) * k as f64 / (n - 1) as f64).clamp(fa, fb),
            })
            .collect()
    };
    frames.dedup();
    frames
}

fn video_json(o: &Path, src: &VideoSource) -> Value {
    json!({"path": o.canonicalize().unwrap_or(o.to_path_buf()).to_string_lossy(), "duration_s": duration_s(src), "fps": (src.fps * 1000.0).round() / 1000.0, "width": src.width, "height": src.height})
}

/// Every frame of a window measured, nothing written: where the picture jumped, where a
/// colour appeared that was not there, which frames repeat the one before.
fn stats(o: &InspectOpts, src: &VideoSource, (fa, end): (u32, u32), roi: Option<Rect>, t0: Instant) -> Result<Value> {
    let mut pending: Option<crate::repeats::Pending> = None;
    let n = (end - fa) as usize;
    let (w, h) = fast::scan_size(src);
    let mut watch = crate::watch::Watch::new(w, h, src.fps, src.width, src.height);
    // The region in analysis pixels.
    let (sx, sy) = (w as f64 / src.width as f64, h as f64 / src.height as f64);
    let (x0, y0, x1, y1) = match roi {
        Some(r) => (
            (r.x0 as f64 * sx) as usize,
            (r.y0 as f64 * sy) as usize,
            ((r.x1 as f64 * sx).ceil() as usize).clamp(1, w),
            ((r.y1 as f64 * sy).ceil() as usize).clamp(1, h),
        ),
        None => (0, 0, w, h),
    };
    let (x0, y0) = (x0.min(x1 - 1), y0.min(y1 - 1));
    let mut prev: Vec<u8> = vec![];
    let mut diff: Vec<f64> = Vec::with_capacity(n);
    let got = video::decode_yuv_frames(&src.path, w, h, Some((fa as usize, n)), |k, y, u, v| {
        watch.push(y, u, v, fast::time_of(src, fa as usize + k));
        let mut sum = 0u64;
        if !prev.is_empty() {
            for py in y0..y1 {
                sum += y[py * w + x0..py * w + x1].iter().zip(&prev[py * w + x0..py * w + x1]).map(|(p, q)| p.abs_diff(*q) as u64).sum::<u64>();
            }
        }
        diff.push(sum as f64 / ((x1 - x0) * (y1 - y0)) as f64);
        prev = y.to_vec();
    })?;
    if got == 0 {
        bail!("no frame of the window could be decoded: the file may be truncated or damaged");
    }
    let out = watch.finish(fast::time_of(src, fa as usize + got));
    let inside = |r: &Option<Rect>| r.filter(|r| roi.is_none_or(|q| q.intersect(r).area() > 0));
    let r2 = |x: f64| (x * 100.0).round() / 100.0;

    // A frame stands out when it differs from the previous one far more than its neighbours do.
    let local = |k: usize| {
        let mut nb: Vec<f64> = (k.saturating_sub(8)..(k + 9).min(got)).filter(|&j| j != k && j > 0).map(|j| diff[j]).collect();
        nb.sort_by(|p, q| p.total_cmp(q));
        nb.get(nb.len() / 2).copied().unwrap_or(0.0)
    };
    let mut ranked: Vec<(f64, usize, &str)> = vec![];
    let mut repeats: Vec<(usize, usize)> = vec![];
    for k in 1..got {
        let med = local(k);
        let colour = inside(&out.color_bbox[k]).map(|_| out.color_new[k] as f64).unwrap_or(0.0);
        if colour > 0.0 {
            ranked.push((1000.0 + colour, k, "new_colour"));
        } else if diff[k] >= 0.3 && diff[k] >= 2.5 * med + 0.3 {
            ranked.push((diff[k] / (med + 0.3), k, "jump"));
        }
        if med > 0.5 && diff[k] < 0.1 * med {
            match repeats.last_mut() {
                Some(l) if l.0 + l.1 == k => l.1 += 1,
                _ => repeats.push((k, 1)),
            }
        }
    }
    ranked.sort_by(|p, q| q.0.total_cmp(&p.0));
    ranked.truncate(o.top);
    ranked.sort_by_key(|r| r.1);
    let anomalies: Vec<Value> = ranked
        .iter()
        .map(|&(_, k, why)| {
            let f = fa + k as u32;
            let mut v = json!({"t_s": secs_of(src, f), "frame": f, "why": why, "diff_prev": r2(diff[k]), "neighbours_diff": r2(local(k)), "color_anomaly": r2(out.color_new[k] as f64)});
            if let Some(bb) = inside(&out.color_bbox[k]).or(inside(&out.peak_bbox[k])) {
                v["peak_bbox"] = json!(xywh(&bb));
            }
            v
        })
        .collect();
    let mut sorted = diff[1.min(got - 1)..].to_vec();
    sorted.sort_by(|p, q| p.total_cmp(q));
    let pct = |p: f64| r2(sorted[((sorted.len() - 1) as f64 * p) as usize]);
    let mut m = json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "video": video_json(&o.video, src),
        "window": {"start_s": secs_of(src, fa), "end_s": end_secs(src, fa + got as u32), "frames": got, "frame_range": [fa, fa + got as u32]},
        "stats": {"diff_median": pct(0.5), "diff_p95": pct(0.95), "diff_max": pct(1.0)},
        "anomalies": anomalies,
        "repeats": repeats.iter().map(|&(k, len)| json!({"t_s": secs_of(src, fa + k as u32), "frame": fa + k as u32, "frames": len})).collect::<Vec<_>>(),
        "images_written": 0,
        "units": "Nothing was written. diff_prev: mean absolute difference to the previous frame, 0-255, at analysis resolution. color_anomaly: percent of the picture with a saturated colour that was not there one frame earlier. peak_bbox: x,y,width,height in source pixels, where it happened. why: new_colour, or jump (far more difference than the neighbouring frames). frame: the frame number, exact; t_s is the same moment rounded to the millisecond. window: half-open, like every range here: frame_range is the first frame and the frame after the last, end_s is where that frame starts (or the end of the video). Look at one with `retina inspect --frame <frame> --crop <peak_bbox>` (or `--at <t_s>`), or at several with `retina sheet --frames <first>..<end>`.",
    });
    if let Some(r) = roi {
        m["bbox_xywh"] = json!(xywh(&r));
    }
    if let Some(req) = &o.repeat {
        let (d, events) = repeat_window(&o.video, src, req, (fa as usize, end as usize))?;
        m["repeat_details"] = d;
        pending = Some(events);
    }
    if o.per_frame {
        m["frames"] = json!({
            "frame": (0..got).map(|k| fa + k as u32).collect::<Vec<_>>(),
            "t_s": (0..got).map(|k| secs_of(src, fa + k as u32)).collect::<Vec<_>>(),
            "diff_prev": diff.iter().map(|d| r2(*d)).collect::<Vec<_>>(),
            "color_anomaly": out.color_new.iter().map(|c| r2(*c as f64)).collect::<Vec<_>>(),
        });
    }
    if let Some(e) = pending {
        e.commit()?;
    }
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    Ok(m)
}

/// `repeat_details` for the frames `[first, end)` of an inspect window: the canonical detectors
/// read from the first frame (the stutter heuristic's threshold can carry over from any earlier
/// frame) to [`crate::repeats::STUTTER_LOOKAHEAD`] frames past the window, over the whole
/// picture (`--crop` does not apply), and report only the window's pairs.
fn repeat_window(path: &Path, src: &VideoSource, req: &crate::repeats::Request, (first, end): (usize, usize)) -> Result<(Value, crate::repeats::Pending)> {
    let mut v = crate::media::decode::Video::open(path)?;
    crate::repeats::prepare(&mut v);
    let n = v.frames();
    let stop = (end + crate::repeats::STUTTER_LOOKAHEAD).min(n);
    let scope = if first == 0 && end >= n { "full" } else { "window" };
    let (mut col, events) = req.collector(src, (first, end), scope)?;
    let (w, h) = fast::scan_size(src);
    let hash = col.wants_hash();
    let mut prev: Option<crate::media::frame::Yuv> = None;
    video::decode_yuv_tapped(
        &v,
        w,
        h,
        (0, stop),
        video::native_bytes(&v),
        |nv| crate::repeats::native_of(nv, hash),
        |k, y, native| {
            let m = prev.as_ref().map_or(0.0, |p| fast::frame_differences([&p.y, &p.u, &p.v], [&y.y, &y.u, &y.v]).1);
            col.push(k, m, native);
            prev = Some(y);
        },
    )?;
    Ok((col.finish(stop)?, events))
}

pub fn inspect(o: &InspectOpts) -> Result<Value> {
    let t0 = Instant::now();
    if o.at.is_none() && o.window.is_none() && o.at_frame.is_none() && o.frames.is_none() {
        bail!("give --at <seconds>, --frame <n>, --window <start>..<end> or --frames <first>..<end>");
    }
    if (o.at.is_some() && o.at_frame.is_some()) || (o.window.is_some() && o.frames.is_some()) {
        bail!("give a moment either in seconds (--at, --window) or in frames (--frame, --frames), not both");
    }
    if !(o.scale.is_finite() && o.scale > 0.0 && o.scale <= 8.0) {
        bail!("--scale must be above 0 and at most 8");
    }
    if o.max_frames == 0 {
        bail!("--max-frames must be at least 1");
    }
    if let Some(r) = &o.repeat {
        // Stats-only writes nothing else: only the input is claimed.
        r.check(&crate::repeats::Claims { inputs: vec![o.video.clone()], ..Default::default() })?;
    }
    let (src, _) = video::probe_full(&o.video)?;
    let dur = duration_s(&src);
    let check = |t: f64, what: &str| -> Result<()> {
        if !t.is_finite() || t < 0.0 || t > dur {
            bail!("{what} {t} s is outside the video (0 to {dur:.3} s)");
        }
        Ok(())
    };
    let roi = region_of(&src, o.crop)?;
    // The window as frames `[first, end)`, and the times its samples are spread between.
    // Frame numbers are used as they are; only times are looked up.
    let window: Option<((u32, u32), (f64, f64))> = match (o.frames, o.window) {
        (Some(fr), _) => {
            let (a, b) = frames_range(&src, fr)?;
            Some(((a, b), (fast::time_of(&src, a as usize), fast::time_of(&src, b as usize - 1))))
        }
        (None, Some((a, b))) => {
            check(a, "--window start")?;
            if !o.stats_only {
                check(b.min(dur), "--window end")?;
            }
            Some((window_range(&src, a, b.min(dur)), (a, b.min(dur))))
        }
        (None, None) => None,
    };
    if o.stats_only {
        let Some((range, _)) = window else { bail!("--stats-only needs --window <start>..<end> or --frames <first>..<end>") };
        return stats(o, &src, range, roi, t0);
    }
    let mut frames: Vec<u32> = vec![];
    let mut in_window = 0;
    if let Some((range, times)) = window {
        in_window = (range.1 - range.0) as usize;
        frames = sample_range(&src, range, times, o.max_frames);
    }
    match (o.at_frame, o.at) {
        (Some(f), _) if (f as usize) < src.frames() => frames.push(f),
        (Some(f), _) => bail!("--frame {f} is outside the video (frames 0 to {})", src.frames().saturating_sub(1)),
        (None, Some(t)) => {
            check(t, "--at")?;
            frames.push(frame_at(&src, t));
        }
        (None, None) => {}
    }
    frames.sort_unstable();
    frames.dedup();
    if frames.len() > MAX_INSPECT_FRAMES {
        bail!("{} images is more than one inspect writes ({MAX_INSPECT_FRAMES}). To measure every frame without writing any, add --stats-only; to see many moments in one image, use `retina sheet`", frames.len());
    }

    let region = roi.unwrap_or(Rect::new(0, 0, src.width as i32, src.height as i32));
    let (ow, oh) = (((region.w() as f64 * o.scale).round() as u32).max(1), ((region.h() as f64 * o.scale).round() as u32).max(1));
    // No image API takes more than 8000 px on an edge, and an image that large is gigabytes of
    // memory here.
    if ow.max(oh) > MAX_IMAGE_EDGE {
        bail!("--scale {} would make {ow}x{oh} px images; the longest edge allowed is {MAX_IMAGE_EDGE} px. Use --crop or a smaller --scale", o.scale);
    }
    let out_abs = absolute(&o.out)?;
    start_clean(&out_abs, "inspect.json");
    let names: Vec<String> = frames.iter().map(|&f| format!("inspect_f{f:06}_{}ms.png", (secs_of(&src, f) * 1000.0).round() as i64)).collect();
    let paths: Vec<PathBuf> = names.iter().map(|n| out_abs.join(n)).collect();

    // Export a few frames at a time; compare each image with the one before it.
    let tokens = o.cost.deliver(ow, oh).2;
    let mut images = vec![];
    let mut prev: Option<crate::util::Rgb> = None;
    let mut be = CpuBackend;
    for (chunk, cpaths) in frames.chunks(8).zip(paths.chunks(8)) {
        let reqs: Vec<ExportRequest> = chunk.iter().map(|&f| ExportRequest { frame: f, roi, out_w: ow, out_h: oh }).collect();
        let imgs = be.export(&src, &reqs)?;
        imgs.par_iter().zip(cpaths).try_for_each(|(img, p)| img.write_png(p))?;
        for ((img, &f), p) in imgs.into_iter().zip(chunk).zip(cpaths) {
            let mut v = json!({"file": p.file_name().map(|n| n.to_string_lossy()), "t_s": secs_of(&src, f), "frame": f, "size": [ow, oh], "tokens": tokens});
            if let Some(q) = &prev {
                let d = img.data.iter().zip(&q.data).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() as f64 / img.data.len().max(1) as f64;
                v["diff_prev"] = json!((d * 100.0).round() / 100.0);
                if d < 0.05 {
                    v["same_as_prev"] = json!(true);
                }
            }
            images.push(v);
            prev = Some(img);
        }
    }
    let mut m = json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "video": video_json(&o.video, &src),
        "bbox_xywh": xywh(&region),
        "scale": o.scale,
        "cost_model": o.cost.name(),
        "tokens": {"estimated": tokens as u64 * images.len() as u64, "per_image": tokens},
        "images": images,
        "units": "Image files are in out_dir. frame: the frame number, exact (usable as --frame, or in --frames and `trim --start-frame/--end-frame`). t_s: seconds from the first frame, rounded to the millisecond. window: half-open (frame_range is the first frame and the frame after the last; end_s is not in the window). diff_prev: mean absolute difference to the previous image, 0-255; same_as_prev marks a repeated frame.",
    });
    let mut notes: Vec<String> = vec![];
    // The cost model shrinks large images before the model sees them: enlarging past that
    // point costs tokens and adds nothing.
    let (dw, dh, _) = o.cost.deliver(ow, oh);
    if dw < ow || dh < oh {
        notes.push(format!(
            "At {ow}x{oh} px these images are larger than the `{}` cost model delivers ({dw}x{dh}); use --crop or a smaller --scale to keep the detail.",
            o.cost.name()
        ));
    }
    if let Some(((fa, end), (a, b))) = window {
        // A window given in frames is printed as the times of its frames; one given in
        // seconds as it was given. Both are half-open.
        let (start_s, end_s) = if o.frames.is_some() { (secs_of(&src, fa), end_secs(&src, end)) } else { (a, b) };
        m["window"] = json!({"start_s": start_s, "end_s": end_s, "frames_in_window": in_window, "frame_range": [fa, end]});
        if in_window > o.max_frames {
            notes.push(format!("The window holds {in_window} frames; {} of them, evenly spaced in time, were exported. Narrow the window, raise --max-frames, or use --stats-only to measure every frame.", o.max_frames));
        }
    }
    if !notes.is_empty() {
        m["notes"] = json!(notes);
    }
    m["out_dir"] = json!(out_abs.to_string_lossy());
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    write_index(&out_abs, "inspect.json", &m)?;
    Ok(m)
}

// ---- sheet ----

pub struct SheetOpts {
    pub video: PathBuf,
    /// The image to write (`.png`), or a directory to write `sheet.png` into.
    pub out: PathBuf,
    pub window: Option<(f64, f64)>,
    /// Frame numbers `[start, end)`, instead of `window`.
    pub frames: Option<(u32, u32)>,
    pub crop: Option<[i32; 4]>,
    pub cols: usize,
    pub rows: usize,
    pub max_tiles: Option<usize>,
    pub cost: Profile,
}

/// Many moments of a time range in one image, each tile with its time burned in.
pub fn sheet(o: &SheetOpts) -> Result<Value> {
    let t0 = Instant::now();
    if o.cols == 0 || o.rows == 0 || o.cols > 12 || o.rows > 12 {
        bail!("--cols and --rows must be between 1 and 12");
    }
    let (src, _) = video::probe_full(&o.video)?;
    let dur = duration_s(&src);
    if o.window.is_some() && o.frames.is_some() {
        bail!("give the range either in seconds (--window) or in frames (--frames), not both");
    }
    let ((fa, end), (a, b)) = match o.frames {
        Some(fr) => {
            let (a, b) = frames_range(&src, fr)?;
            ((a, b), (fast::time_of(&src, a as usize), fast::time_of(&src, b as usize - 1)))
        }
        None => {
            let (a, b) = o.window.unwrap_or((0.0, dur));
            if a > dur {
                bail!("--window start {a} s is outside the video (0 to {dur:.3} s)");
            }
            (window_range(&src, a, b.min(dur)), (a, b.min(dur)))
        }
    };
    let roi = region_of(&src, o.crop)?;
    if o.max_tiles == Some(0) {
        bail!("--max-tiles must be at least 1");
    }
    let want = o.max_tiles.unwrap_or(o.cols * o.rows).clamp(1, 64);
    let frames = sample_range(&src, (fa, end), (a, b), want);
    let tiles: Vec<Tile> = frames.iter().map(|&f| Tile { frame: f, t: secs_of(&src, f), tag: None }).collect();
    let cols = o.cols.min(tiles.len());
    // As wide as a model reads at full size, and no taller: with many rows the tiles shrink.
    let region = roi.map(|r| (r.w() as u32, r.h() as u32)).unwrap_or((src.width, src.height));
    let (_, h, tw, _) = sheet::grid_size(region, tiles.len(), cols, None);
    let tile_w = (h > sheet::MAX_EDGE).then(|| ((tw as f64 * sheet::MAX_EDGE as f64 / h as f64) as u32).max(32));
    let img = sheet::grid(&src, &tiles, cols, tile_w, roi)?;
    let file = if o.out.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        if let Some(parent) = o.out.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        o.out.clone()
    } else {
        absolute(&o.out)?.join("sheet.png")
    };
    img.write_png(&file)?;
    let (w, h) = (img.w as u32, img.h as u32);
    let mut m = json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "file": file.canonicalize().unwrap_or(file.clone()).to_string_lossy(),
        "size": [w, h],
        "tokens": o.cost.deliver(w, h).2,
        "cols": cols,
        "rows": tiles.len().div_ceil(cols),
        "window": {"start_s": if o.frames.is_some() { secs_of(&src, fa) } else { a }, "end_s": if o.frames.is_some() { end_secs(&src, end) } else { b }, "frame_range": [fa, end]},
        "tiles": tiles.iter().map(|t| json!({"t_s": t.t, "frame": t.frame})).collect::<Vec<_>>(),
        "units": "One image; tiles run left to right, top to bottom, each with its time in seconds burned into its top-left corner. frame: the tile's frame number, exact; window: half-open (frame_range is the first frame of the range and the frame after its last; end_s is where that frame starts, or the end of the video).",
    });
    if let Some(r) = roi {
        m["bbox_xywh"] = json!(xywh(&r));
    }
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    Ok(m)
}

// ---- audio ----

/// The `audio` section: `Null` when the file has no audio track, `{"error": ...}` when it
/// cannot be decoded (the video analysis goes on). With `wav`, the track is also written as
/// 16-bit PCM WAV. `compact` shortens the lists for the manifest.
pub fn audio_section(video: &Path, wav: Option<&Path>, compact: bool) -> Result<Value> {
    use crate::media::audio as au;
    // Measured while it decodes; the samples are kept only when they are written out.
    let res = match wav {
        None => au::measure_file(video, &Default::default()),
        Some(w) => au::decode_file_stream(video).and_then(|d| {
            d.map(|(pcm, st)| {
                let mut a = au::analyze(&pcm, &Default::default());
                a["offset_s"] = json!((st.offset_s * 1000.0).round() / 1000.0);
                au::write_wav(&pcm, w)?;
                a["wav"] = json!(w.canonicalize().unwrap_or(w.to_path_buf()).to_string_lossy());
                Ok(a)
            })
            .transpose()
        }),
    };
    let mut a = match res {
        Ok(Some(a)) => a,
        Ok(None) => {
            if let Some(w) = wav {
                bail!("{} has no audio track to write to {}", video.display(), w.display());
            }
            return Ok(Value::Null);
        }
        Err(e) => {
            if wav.is_some() {
                return Err(e);
            }
            return Ok(json!({"error": format!("{e:#}")}));
        }
    };
    if compact {
        summarize_audio_lists(&mut a);
        a.as_object_mut().map(|o| o.remove("units"));
    }
    Ok(a)
}

/// Shorten long span lists to the [`MANIFEST_AUDIO_SPANS`] longest of each, in time order,
/// with their counts and the longest silence: a 50-minute talk has hundreds of each, which
/// is tens of kilobytes of JSON that nobody reads whole. `retina audio --json` lists every
/// span. Lists of up to that many spans stay as they are.
pub fn summarize_audio_lists(a: &mut Value) {
    // No audio (null) or an audio error stays as it is.
    if !a.is_object() || a.get("error").is_some() {
        return;
    }
    let span = |x: &Value| x[1].as_f64().unwrap_or(0.0) - x[0].as_f64().unwrap_or(0.0);
    let mut cut = false;
    for k in ["silences", "active_segments"] {
        if k == "silences" {
            if let Some(longest) = a[k].as_array().and_then(|v| v.iter().map(span).max_by(f64::total_cmp)) {
                a["longest_silence_s"] = json!((longest * 1000.0).round() / 1000.0);
            }
        }
        let Some(v) = a.get_mut(k).and_then(|v| v.as_array_mut()) else { continue };
        if v.len() > MANIFEST_AUDIO_SPANS {
            let n = v.len();
            let mut keep: Vec<usize> = (0..n).collect();
            keep.sort_by(|&i, &j| span(&v[j]).total_cmp(&span(&v[i])).then(i.cmp(&j)));
            keep.truncate(MANIFEST_AUDIO_SPANS);
            keep.sort_unstable();
            *v = keep.into_iter().map(|i| v[i].clone()).collect();
            a[format!("{k}_total")] = json!(n);
            cut = true;
        }
    }
    if cut {
        a["lists"] = json!(format!(
            "the {MANIFEST_AUDIO_SPANS} longest spans of each list, in time order; *_total counts them all; `retina audio <video> --json` lists every span"
        ));
    }
}

pub struct AudioCmdOpts {
    pub input: PathBuf,
    pub wav: Option<PathBuf>,
    pub rate: Option<u32>,
    pub mono: bool,
    pub silence_db: f64,
    pub min_silence_s: f64,
}

/// `retina audio`: measure the audio track; optionally write it as WAV (resampled, mixed down).
pub fn audio(o: &AudioCmdOpts) -> Result<Value> {
    use crate::media::audio as au;
    let t0 = Instant::now();
    let opts = au::AudioOpts { silence_db: o.silence_db, min_silence_s: o.min_silence_s, ..Default::default() };
    let no_audio = || anyhow::anyhow!("{} has no audio track", o.input.display());
    let Some(w) = &o.wav else {
        // Measured while it decodes, without holding the samples.
        let a = au::measure_file(&o.input, &opts)?.ok_or_else(no_audio)?;
        let mut m = json!({"retina": env!("CARGO_PKG_VERSION"), "path": o.input.canonicalize().unwrap_or(o.input.clone()).to_string_lossy(), "audio": a});
        m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
        return Ok(m);
    };
    crate::edit::check_output(w, &[&o.input])?;
    if let Some(r) = o.rate {
        if !(4000..=192_000).contains(&r) {
            bail!("--rate must be between 4000 and 192000 Hz");
        }
    }
    let (pcm, st) = au::decode_file_stream(&o.input)?.ok_or_else(no_audio)?;
    let note = if o.mono { au::downmix_note(&pcm, true) } else { None };
    let mut a = au::analyze(&pcm, &opts);
    a["offset_s"] = json!((st.offset_s * 1000.0).round() / 1000.0);
    {
        let mut p = if o.mono { au::remix(&pcm, 1) } else { pcm };
        if let Some(r) = o.rate {
            p = au::resample(&p, r)?;
        }
        au::write_wav(&p, w)?;
        a["wav"] = json!({"path": w.canonicalize().unwrap_or(w.to_path_buf()).to_string_lossy(), "sample_rate": p.rate, "channels": p.channels, "format": "pcm_s16le", "duration_s": (p.duration_s() * 1000.0).round() / 1000.0});
    }
    let mut m = json!({"retina": env!("CARGO_PKG_VERSION"), "path": o.input.canonicalize().unwrap_or(o.input.clone()).to_string_lossy(), "audio": a});
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    if let Some(n) = note {
        m["notes"] = json!([n]);
    }
    Ok(m)
}

pub fn audio_text(v: &Value) -> String {
    let a = &v["audio"];
    let mut s = format!(
        "{}
  {} {} Hz, {} ch, {:.3}s; rms {} dBFS, peak {} dBFS, {}% silent{}{}
",
        v["path"].as_str().unwrap_or(""),
        a["codec"].as_str().unwrap_or(""),
        a["sample_rate"],
        a["channels"],
        a["duration_s"].as_f64().unwrap_or(0.0),
        a["rms_db"],
        a["peak_db"],
        a["silent_pct"],
        if a["is_muted"] == true { ", MUTED" } else { "" },
        match a["clipping_count"].as_u64() {
            Some(0) | None => String::new(),
            Some(n) => format!(", {n} clipping runs"),
        }
    );
    for n in v["notes"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        s += &format!("  note: {n}\n");
    }
    for k in ["silences", "active_segments"] {
        let spans: Vec<String> = a[k].as_array().into_iter().flatten().take(12).map(|x| format!("{}-{}", x[0], x[1])).collect();
        if !spans.is_empty() {
            s += &format!("  {k}: {}\n", spans.join(", "));
        }
    }
    let peaks: Vec<String> = a["peaks"].as_array().into_iter().flatten().map(|p| format!("{}s ({} dB)", p["t_s"], p["db"])).collect();
    if !peaks.is_empty() {
        s += &format!("  peaks: {}\n", peaks.join(", "));
    }
    if let Some(w) = a["wav"]["path"].as_str() {
        s += &format!("  wav: {w}\n");
    }
    s
}

// ---- info ----

pub fn info(video: &Path, cost: Profile, budget: Option<u32>, audio_lists: bool) -> Result<Value> {
    let (src, meta) = video::probe_full(video)?;
    let keys = src.key.iter().filter(|k| **k).count();
    let (n1, t1) = ffmpeg_1fps_tokens(&src, cost);
    let per_frame = cost.deliver(src.width, src.height).2;
    // Where `analyze` starts: the budget given (checked as `analyze` checks it), or the
    // default, held to the cost of one frame per second. The video has not been analyzed
    // here, so whether its manifest fits is not known yet.
    if budget.is_some_and(|b| b < MIN_BUDGET) {
        bail!("--budget-tokens must be at least {MIN_BUDGET}");
    }
    let auto = auto_budget(duration_s(&src));
    let given = budget.is_some();
    let budget = budget.unwrap_or_else(|| default_budget(duration_s(&src), t1));
    let basis = if given {
        "given with --budget-tokens: `analyze` uses it as it is, and stops with the budget to ask for when the manifest text alone needs more".to_string()
    } else if budget < auto {
        format!("default: {auto} for this length (4000 + 60 per second, at most 12000), held to the cost of one frame per second ({t1}) and never under {MIN_BUDGET}; `analyze` raises it, and says so in its notes, when the manifest text alone needs more")
    } else {
        format!("default: 4000 + 60 per second, at most 12000 (one frame per second would cost {t1}); `analyze` raises it, and says so in its notes, when the manifest text alone needs more")
    };
    let mut audio = audio_section(video, None, false)?;
    if !audio_lists {
        summarize_audio_lists(&mut audio);
    }
    Ok(json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "path": video.canonicalize().unwrap_or(video.to_path_buf()).to_string_lossy(),
        "duration_s": duration_s(&src),
        "fps": (src.fps * 1000.0).round() / 1000.0,
        "width": src.width,
        "height": src.height,
        "frames": src.frames(),
        "codec": meta.codec,
        "profile": meta.profile,
        "pix_fmt": meta.pix_fmt,
        "bit_rate": meta.bit_rate,
        "container": meta.container,
        "rotation": meta.rotation,
        // Clockwise display rotation from the MP4 track matrix, already applied: width,
        // height and every decoded frame are upright.
        "rotation_deg": meta.rotation,
        // A mirrored matrix (some front cameras): flipped left to right before the rotation,
        // already applied too.
        "mirrored": meta.mirrored,
        "key_frames": keys,
        "mean_gop_frames": (src.frames() as f64 / keys.max(1) as f64 * 10.0).round() / 10.0,
        "cost_model": cost.name(),
        "tokens": {
            "per_full_frame": per_frame,
            "ffmpeg_1fps": t1,
            "ffmpeg_1fps_frames": n1,
            "retina_budget": budget,
            "retina_budget_source": if given { "given" } else { "default" },
            "retina_budget_is": "the limit `analyze` starts with, estimated before the video is analyzed; tokens.budget_effective in its manifest is the limit it used",
            "retina_budget_basis": basis,
            "retina_budget_min": MIN_BUDGET,
            "ffmpeg_1fps_over_retina": (t1 as f64 / budget.max(1) as f64 * 10.0).round() / 10.0,
        },
        "audio": audio,
    }))
}

// ---- text output for people ----

pub fn info_text(v: &Value) -> String {
    let t = &v["tokens"];
    format!(
        "{}\n  {}x{} @ {} fps, {:.3}s, {} frames, {} ({})\n  key frames: {} (one per {} frames)\n  tokens ({} cost model): ffmpeg fps=1 -> {} frames, ~{} tokens; retina starting budget {} ({})\n  budget: {}\n",
        v["path"].as_str().unwrap_or(""),
        v["width"],
        v["height"],
        v["fps"],
        v["duration_s"].as_f64().unwrap_or(0.0),
        v["frames"],
        v["codec"].as_str().unwrap_or(""),
        v["pix_fmt"].as_str().unwrap_or(""),
        v["key_frames"],
        v["mean_gop_frames"],
        v["cost_model"].as_str().unwrap_or(""),
        t["ffmpeg_1fps_frames"],
        t["ffmpeg_1fps"],
        t["retina_budget"],
        match t["ffmpeg_1fps_over_retina"].as_f64() {
            Some(r) if r >= 1.0 => format!("{r}x fewer"),
            _ => "this clip is short: one frame per second is already cheaper".to_string(),
        },
        t["retina_budget_basis"].as_str().unwrap_or(""),
    ) + &match &v["audio"] {
        Value::Null => "  audio: none\n".to_string(),
        a if a["error"].is_string() => format!("  audio: {}\n", a["error"].as_str().unwrap_or("")),
        a => format!("  audio: {} {} Hz, {} ch, rms {} dBFS, peak {} dBFS, {}% silent{}\n", a["codec"].as_str().unwrap_or(""), a["sample_rate"], a["channels"], a["rms_db"], a["peak_db"], a["silent_pct"], if a["is_muted"] == true { ", MUTED" } else { "" }),
    }
}

pub fn inspect_text(v: &Value) -> String {
    let mut s = String::new();
    if v["images_written"] == 0 {
        for a in v["anomalies"].as_array().into_iter().flatten() {
            s += &format!(
                "{:.3}s  {:<10} diff {} (neighbours {}), new colour {}%{}\n",
                a["t_s"].as_f64().unwrap_or(0.0),
                a["why"].as_str().unwrap_or(""),
                a["diff_prev"],
                a["neighbours_diff"],
                a["color_anomaly"],
                a["peak_bbox"].as_array().map(|b| format!(" at {},{},{},{}", b[0], b[1], b[2], b[3])).unwrap_or_default()
            );
        }
        for r in v["repeats"].as_array().into_iter().flatten() {
            s += &format!("{:.3}s  {} repeated frames\n", r["t_s"].as_f64().unwrap_or(0.0), r["frames"]);
        }
        if v["repeat_details"].is_object() {
            s += &crate::repeats::text(&v["repeat_details"]);
        }
        return s + &format!("{} frames measured, no image written ({} ms)\n", v["window"]["frames"], v["elapsed_ms"]);
    }
    for i in v["images"].as_array().into_iter().flatten() {
        s += &format!(
            "{:.3}s  {}{}\n",
            i["t_s"].as_f64().unwrap_or(0.0),
            Path::new(v["out_dir"].as_str().unwrap_or("")).join(i["file"].as_str().unwrap_or("")).display(),
            if i["same_as_prev"] == true { "  (same as previous)" } else { "" }
        );
    }
    s += &format!("{} images, ~{} tokens; index: inspect.json\n", v["images"].as_array().map(|a| a.len()).unwrap_or(0), v["tokens"]["estimated"]);
    s
}

pub fn sheet_text(v: &Value) -> String {
    format!(
        "{}\n{} tiles, {}x{} px, ~{} tokens ({} ms)\n",
        v["file"].as_str().unwrap_or(""),
        v["tiles"].as_array().map(|a| a.len()).unwrap_or(0),
        v["size"][0],
        v["size"][1],
        v["tokens"],
        v["elapsed_ms"]
    )
}
