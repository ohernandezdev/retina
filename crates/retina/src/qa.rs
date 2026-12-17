//! `retina qa`: one command that tells an agent whether a video it rendered or edited is fit
//! to ship. Black gaps, freezes and judder, one- or two-frame glitches, missing, muted or
//! clipping audio, and audio/video duration mismatch, each with exact times.

use crate::backend::VideoSource;
use crate::fast;
use crate::media::audio;
use crate::video;
use anyhow::Result;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Instant;

pub struct QaOpts {
    pub video: PathBuf,
    /// A missing or muted audio track is a failure, not a warning.
    pub require_audio: bool,
    /// The video is meant to be silent: no audio checks.
    pub no_audio: bool,
    /// `--repeat-details`: exact copies, near-identical changes and the stutter heuristic, apart.
    pub repeat: Option<crate::repeats::Request>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sev {
    Warn,
    Fail,
}

struct Issue {
    sev: Sev,
    kind: &'static str,
    start: f64,
    end: f64,
    msg: String,
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Per-frame measurements from one decode pass at thumbnail size.
struct Pass {
    /// Mean luma, limited range (16 is black).
    mean_y: Vec<f32>,
    /// 99.9th percentile of luma.
    top_y: Vec<u8>,
    /// Largest chroma deviation from neutral.
    max_c: Vec<u8>,
    /// Mean absolute luma+chroma difference to the previous frame.
    delta: Vec<f32>,
    /// Preserve luma motion at full strength and retain changes in colour.
    motion_delta: Vec<f32>,
    /// Frames `k` that differ strongly from both neighbours while the neighbours match
    /// (a one- or two-frame flash), with the length of the flash and its average colour.
    glitches: Vec<(usize, usize, [u8; 3])>,
    discontinuities: Vec<crate::continuity::Change>,
}

type Planes = (Vec<u8>, Vec<u8>, Vec<u8>);

/// Combined difference for freeze/flash checks, and motion for repeat runs.
/// The combined mean dilutes purely monochrome motion. A colour change
/// with little luma change also rules out a repeat.
fn differences(a: &Planes, b: &Planes) -> (f32, f32) {
    fast::frame_differences([&a.0, &a.1, &a.2], [&b.0, &b.1, &b.2])
}

#[test]
fn motion_preserves_both_luma_and_colour_changes() {
    let black = (vec![16; 4], vec![128], vec![128]);
    let grey = (vec![17; 4], vec![128], vec![128]);
    let colour = (vec![16; 4], vec![134], vec![128]);
    assert_eq!(differences(&black, &grey).1, 1.0);
    assert_eq!(differences(&black, &colour).1, 2.0);
    assert_eq!(differences(&black, &black).1, 0.0);
}

fn pass(video: &crate::media::decode::Video, src: &VideoSource, col: Option<&mut crate::repeats::Collector>) -> Result<Pass> {
    let (w, h) = fast::scan_size(src);
    let mut p = Pass { mean_y: vec![], top_y: vec![], max_c: vec![], delta: vec![], motion_delta: vec![], glitches: vec![], discontinuities: vec![] };
    let mut continuity = crate::continuity::Detector::new(w, h);
    // The last four frames, for flash detection.
    let mut ring = std::collections::VecDeque::with_capacity(4);
    let diff = |a: &Planes, b: &Planes| differences(a, b).0;
    let mut each = |k: usize, frame: crate::media::frame::Yuv| -> f32 {
        let (y, u, v) = (frame.y, frame.u, frame.v);
        continuity.push(k, fast::time_of(src, k), &y);
        let n = y.len() as f32;
        let mut hist = [0u32; 256];
        y.iter().for_each(|&x| hist[x as usize] += 1);
        p.mean_y.push(hist.iter().enumerate().map(|(y, count)| y as u32 * count).sum::<u32>() as f32 / n);
        let mut acc = 0u32;
        let lim = (y.len() as f32 * 0.999) as u32;
        p.max_c.push(u.iter().chain(v.iter()).map(|&c| c.abs_diff(128)).max().unwrap_or(0));
        p.top_y.push(
            hist.iter()
                .position(|c| {
                    acc += c;
                    acc >= lim
                })
                .unwrap_or(255) as u8,
        );
        let cur = (y, u, v);
        let (delta, motion) = ring.back().map(|(b, _)| differences(b, &cur)).unwrap_or_default();
        p.delta.push(delta);
        p.motion_delta.push(motion);
        if ring.len() == 4 {
            ring.pop_front();
        }
        ring.push_back((cur, delta));
        // With frames a, b, c (and d): b is a flash when it differs from a and c, and a ~ c.
        // A two-frame flash: b and c differ from a and d, and a ~ d.
        let len = ring.len();
        if len >= 3 {
            let ((a, _), (b, ab), (c, bc)) = (&ring[len - 3], &ring[len - 2], &ring[len - 1]);
            if *ab > 18.0 && *bc > 18.0 && diff(a, c) < 0.3 * ab.min(*bc) {
                p.glitches.push((k - 1, 1, mean_rgb(b)));
            }
        }
        if len >= 4 {
            let ((a, _), (b, ab), (_, bc), (d, cd)) = (&ring[0], &ring[1], &ring[2], &ring[3]);
            let edge = ab.min(*cd);
            if edge > 18.0 && *bc < 0.5 * edge && diff(a, d) < 0.3 * edge && !p.glitches.iter().any(|g| g.0 + 1 >= k - 2) {
                p.glitches.push((k - 2, 2, mean_rgb(b)));
            }
        }
        motion
    };
    match col {
        None => {
            video::decode_yuv_owned_from(video, w, h, |k, frame| {
                each(k, frame);
            })?;
        }
        Some(c) => {
            let hash = c.wants_hash();
            video::decode_yuv_tapped(
                video,
                w,
                h,
                (0, video.frames()),
                video::native_bytes(video),
                |n| crate::repeats::native_of(n, hash),
                |k, frame, native| {
                    let m = each(k, frame);
                    c.push(k, m, native);
                },
            )?;
        }
    }
    p.discontinuities = continuity.finish();
    Ok(p)
}

fn mean_rgb(f: &Planes) -> [u8; 3] {
    let m = |v: &[u8]| v.iter().map(|&x| x as f64).sum::<f64>() / v.len().max(1) as f64;
    let (y, u, v) = ((m(&f.0) - 16.0) * 1.164, m(&f.1) - 128.0, m(&f.2) - 128.0);
    let c = |x: f64| x.round().clamp(0.0, 255.0) as u8;
    [c(y + 1.596 * v), c(y - 0.392 * u - 0.813 * v), c(y + 2.017 * u)]
}

fn colour_name(c: [u8; 3]) -> &'static str {
    let (r, g, b) = (c[0] as i32, c[1] as i32, c[2] as i32);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    if mx < 40 {
        return "black";
    }
    if mx - mn < 30 {
        return if mn > 200 { "white" } else { "grey" };
    }
    if r >= mx - 20 && b >= mx - 20 && g < mn + 40 {
        "magenta"
    } else if r >= mx - 20 && g >= mx - 30 {
        "yellow"
    } else if g >= mx - 20 && b >= mx - 20 {
        "cyan"
    } else if r == mx {
        "red"
    } else if g == mx {
        "green"
    } else {
        "blue"
    }
}

/// Audio that starts this far (seconds) before or after the first frame is reported: about one
/// frame at 25 fps, below what people notice as out of sync.
const AV_OFFSET_S: f64 = 0.04;

/// Coalesce only *observed* evenly spaced singletons. Frame ranges are
/// half-open. A stride never crosses a missing repeat or an extended run.
/// With irregular timestamps retain one explicit time span per run.
fn repeat_ranges(runs: &[fast::Repeat], cfr: bool, time: impl Fn(usize) -> f64) -> (Vec<Value>, Vec<Value>) {
    let (mut frames, mut times) = (vec![], vec![]);
    let mut i = 0;
    while i < runs.len() {
        let start = runs[i].f_start as usize;
        let single = |j: usize| runs.get(j).is_some_and(|r| r.frames == 1);
        let mut step = 1;
        if cfr && single(i) && single(i + 1) && single(i + 2) {
            let gap = runs[i + 1].f_start - runs[i].f_start;
            if runs[i + 2].f_start - runs[i + 1].f_start == gap {
                step = gap;
                while single(i + 1) && runs[i + 1].f_start - runs[i].f_start == gap {
                    i += 1;
                }
            }
        }
        let end = (runs[i].f_start + runs[i].frames) as usize;
        frames.push(if step > 1 { json!([start, end, step]) } else { json!([start, end]) });
        times.push(json!([r3(time(start)), r3(time(end))]));
        i += 1;
    }
    (frames, times)
}

#[test]
fn compact_ranges_keep_exact_ids_and_vfr_times() {
    let runs = [(1, 1), (3, 1), (5, 1), (9, 1), (11, 2)].map(|(f_start, frames)| fast::Repeat { f_start, frames });
    let (f, t) = repeat_ranges(&runs, true, |i| i as f64 / 10.);
    assert_eq!(json!(f), json!([[1, 6, 2], [9, 10], [11, 13]]));
    assert_eq!(json!(t), json!([[0.1, 0.6], [0.9, 1.0], [1.1, 1.3]]));
    let (f, t) = repeat_ranges(&runs, false, |i| (i * i) as f64 / 100.);
    assert_eq!(json!(f), json!([[1, 2], [3, 4], [5, 6], [9, 10], [11, 13]]));
    assert_eq!(t[4], json!([1.21, 1.69]));
}

pub fn qa(o: &QaOpts) -> Result<Value> {
    report(o, false)
}

/// Text-only measurement path, with the same verdict and exit status as full QA.
pub fn qa_brief(o: &QaOpts) -> Result<Value> {
    report(o, true)
}

fn report(o: &QaOpts, brief: bool) -> Result<Value> {
    let t0 = Instant::now();
    let mut video = crate::media::decode::Video::open(&o.video)?;
    let (src, meta) = video::source_of(&video, &o.video);
    let dur = fast::time_of(&src, src.frames());
    // A demuxer that converts each edit to whole media ticks can drift
    // even when the movie endpoint agrees exactly with the audio.
    let track = video.track();
    let movie = video.mp4.movie_timescale.max(1) as i128;
    let media = track.timescale.max(1) as i128;
    let mut error = 0i128;
    let mut worst = 0i128;
    for edit in &track.edits {
        let exact = edit.duration as i128 * media;
        error += ((exact + movie / 2) / movie) * movie - exact;
        worst = worst.max(error.abs());
    }
    let drift = worst as f64 / (media * movie) as f64;
    let clock_drift = drift > 0.000001 && worst * 2 > movie;
    // Keep thumbnail read-ahead modest while decoding jobs in parallel.
    video.mapped_buffer = Some(16 << 20);
    let (mut col, events) = match &o.repeat {
        Some(r) => {
            r.check(&crate::repeats::Claims { inputs: vec![o.video.clone()], ..Default::default() })?;
            crate::repeats::prepare(&mut video);
            let (c, e) = r.collector(&src, (0, src.frames()), "full")?;
            (Some(c), Some(e))
        }
        None => (None, None),
    };
    let (p, audio_res) = if o.no_audio {
        (pass(&video, &src, col.as_mut()), Ok(None))
    } else {
        rayon::join(|| pass(&video, &src, col.as_mut()), || audio::measure_file(&o.video, &Default::default()))
    };
    let p = p?;
    let details = col.map(|c| c.finish(video.frames())).transpose()?;
    let n = p.mean_y.len();
    let fps = src.fps;
    let t = |f: usize| if f == src.frames() { dur } else { fast::time_of(&src, f) };
    let mut black_spans = vec![];
    let mut freezes = vec![];
    let mut issues: Vec<Issue> = vec![];

    if clock_drift {
        issues.push(Issue {
            sev: Sev::Warn,
            kind: "edit_clock_drift",
            start: 0.,
            end: dur,
            msg: format!("rounding video edits to media ticks shifts playback by up to {:.3} ms", drift * 1000.),
        });
    }
    if n < src.frames() {
        issues.push(Issue {
            sev: Sev::Fail,
            kind: "decode_error",
            start: t(n),
            end: dur,
            msg: format!("only {n} of {} frames decode: the file is truncated or damaged", src.frames()),
        });
    }

    // Black: luma at black level almost everywhere (a small bright detail, such as eyes in
    // the dark, is content) and no colour.
    let black: Vec<bool> = (0..n).map(|k| p.mean_y[k] < 20.0 && p.top_y[k] < 34 && p.max_c[k] < 10).collect();
    let mut k = 0;
    let mut black_total = 0.0;
    while k < n {
        if !black[k] {
            k += 1;
            continue;
        }
        let s = k;
        while k < n && black[k] {
            k += 1;
        }
        let (a, b) = (t(s), t(k));
        if brief {
            black_spans.push(json!([s, k, r3(a), r3(b)]));
        }
        let len = b - a;
        black_total += len;
        if s == 0 && k == n {
            issues.push(Issue { sev: Sev::Fail, kind: "all_black", start: 0.0, end: dur, msg: "every frame is black".into() });
        } else if s == 0 {
            if len > 1.0 {
                issues.push(Issue { sev: Sev::Warn, kind: "black_start", start: a, end: b, msg: format!("the video opens on {len:.2} s of black") });
            }
        } else if k == n {
            if len > 2.0 {
                issues.push(Issue { sev: Sev::Warn, kind: "black_end", start: a, end: b, msg: format!("the video ends on {len:.2} s of black") });
            }
        } else if len >= 3.0 {
            issues.push(Issue {
                sev: Sev::Fail,
                kind: "black_gap",
                start: a,
                end: b,
                msg: format!("{len:.2} s of black in the middle of the video (missing clip or failed render?)"),
            });
        } else if len >= 0.25 {
            issues.push(Issue { sev: Sev::Warn, kind: "black_gap", start: a, end: b, msg: format!("{len:.2} s of black in the middle of the video") });
        }
    }

    // Freezes: the picture stops for half a second or more while the video around it moves.
    let med = |a: usize, b: usize| -> f32 {
        let mut v: Vec<f32> = p.delta[a.min(n)..b.min(n)].to_vec();
        if v.is_empty() {
            return 0.0;
        }
        v.sort_by(|x, y| x.total_cmp(y));
        v[v.len() / 2]
    };
    // Repeated frames decode to (almost) the same pixels; a slow pan does not.
    let still = |k: usize| p.delta[k] < 0.02 && !black[k];
    let span = fps.round().max(1.0) as usize;
    let mut k = 1;
    while k < n {
        if !still(k) {
            k += 1;
            continue;
        }
        let s = k;
        while k < n && still(k) {
            k += 1;
        }
        let len = t(k) - t(s - 1);
        let (before, after) = (med(s.saturating_sub(span), s), med(k + 1, k + 1 + span));
        if len >= 0.5 && before > 0.5 && (after > 0.5 || k >= n) {
            if brief {
                freezes.push(json!([s - 1, k, r3(t(s - 1)), r3(t(k))]));
            }
            issues.push(Issue {
                sev: Sev::Warn,
                kind: "freeze",
                start: t(s - 1),
                end: t(k),
                msg: format!("the picture stops for {len:.2} s ({} repeated frames) while the video around it moves", k - s),
            });
        }
    }
    // Judder: Retina's stutter detector (short runs of repeated frames while the picture
    // moves), spread over the video.
    let all_runs = fast::repeat_runs(&p.motion_delta);
    let runs: Vec<_> = all_runs.iter().filter(|r| t((r.f_start + r.frames) as usize) - t(r.f_start as usize) < 0.5).collect();
    let total_repeats: usize = all_runs.iter().map(|r| r.frames as usize).sum();
    let repeated: usize = runs.iter().map(|r| r.frames as usize).sum();
    let moving = p.motion_delta.iter().filter(|d| **d > 0.5).count();
    if judder_warning(runs.len(), repeated, moving) {
        let a = runs.first().map(|r| t(r.f_start as usize)).unwrap_or(0.0);
        let b = runs.last().map(|r| t((r.f_start + r.frames) as usize)).unwrap_or(dur);
        issues.push(Issue {
            sev: Sev::Warn,
            kind: "judder",
            start: a,
            end: b,
            msg: format!("{repeated} frames in {} runs repeat the previous one while the picture moves: dropped frames, or content at a lower frame rate than the file's {fps:.2} fps", runs.len()),
        });
    }

    for change in p.discontinuities.iter().filter(|change| change.geometry_confirmed) {
        let transition = if change.abrupt { "a cut" } else { "a short blend" };
        issues.push(Issue {
            sev: Sev::Warn,
            kind: "visual_discontinuity",
            start: t(change.start as usize),
            end: t(change.end as usize + 1),
            msg: format!("a subject changes size or position through {transition} while background detail stays in place"),
        });
    }

    // One- or two-frame flashes.
    for &(f, len, c) in &p.glitches {
        let name = colour_name(c);
        issues.push(Issue {
            sev: Sev::Warn,
            kind: "flash",
            start: t(f),
            end: t(f + len).min(dur),
            msg: format!(
                "{len} {} frame{} unlike the frames around {} ({name}, rgb {},{},{}): render glitch or flash cut",
                if len == 1 { "single" } else { "consecutive" },
                if len == 1 { "" } else { "s" },
                if len == 1 { "it" } else { "them" },
                c[0],
                c[1],
                c[2]
            ),
        });
    }

    // Audio.
    let mut audio_json = Value::Null;
    if !o.no_audio {
        match audio_res {
            Ok(None) => issues.push(Issue {
                sev: if o.require_audio { Sev::Fail } else { Sev::Warn },
                kind: "no_audio",
                start: 0.0,
                end: dur,
                msg: "the file has no audio track (pass --no-audio if it is meant to be silent)".into(),
            }),
            Err(e) => issues.push(Issue { sev: Sev::Fail, kind: "audio_error", start: 0.0, end: dur, msg: format!("{e:#}") }),
            Ok(Some(a)) => {
                // Times from the first frame: the audio is laid out on the video's timeline.
                let adur = a["duration_s"].as_f64().unwrap_or(0.0);
                let offset = a["offset_s"].as_f64().unwrap_or(0.0);
                if offset.abs() > AV_OFFSET_S {
                    let (start, end) = if offset > 0.0 { (0.0, offset) } else { (0.0, 0.0) };
                    issues.push(Issue {
                        sev: Sev::Warn,
                        kind: "audio_offset",
                        start,
                        end,
                        msg: if offset > 0.0 {
                            format!("the audio track starts {offset:.3} s after the first frame: the sound is late or the video was cut without it")
                        } else {
                            format!(
                                "the audio track starts {:.3} s before the first frame: that sound is not played with the video and editors cut it",
                                -offset
                            )
                        },
                    });
                }
                if a["is_muted"] == true {
                    issues.push(Issue {
                        sev: Sev::Fail,
                        kind: "muted_audio",
                        start: 0.0,
                        end: adur,
                        msg: format!("the audio track is silent from start to end (peak {} dBFS)", a["peak_db"]),
                    });
                } else {
                    let clips = a["clipping_count"].as_u64().unwrap_or(0);
                    if clips > 0 {
                        let at: Vec<f64> = a["clipping_at_s"].as_array().into_iter().flatten().filter_map(|x| x.as_f64()).collect();
                        issues.push(Issue {
                            sev: if clips >= 20 { Sev::Fail } else { Sev::Warn },
                            kind: "audio_clipping",
                            start: at.first().copied().unwrap_or(0.0),
                            end: at.last().copied().unwrap_or(0.0),
                            msg: format!(
                                "{clips} {} of samples at or above -0.5 dBFS (first at {:.3} s): lower the gain",
                                if clips == 1 { "run" } else { "runs" },
                                at.first().copied().unwrap_or(0.0)
                            ),
                        });
                    }
                    for s in a["silences"].as_array().into_iter().flatten() {
                        let (sa, sb) = (s[0].as_f64().unwrap_or(0.0), s[1].as_f64().unwrap_or(0.0));
                        if sb - sa >= 5.0 && sa > 0.5 && sb < adur - 0.5 {
                            issues.push(Issue {
                                sev: Sev::Warn,
                                kind: "audio_gap",
                                start: sa,
                                end: sb,
                                msg: format!("{:.2} s of silence in the middle of the audio", sb - sa),
                            });
                        }
                    }
                }
                let gap = adur - dur;
                if gap.abs() >= 0.2 {
                    let sev = if gap.abs() >= 1.0 { Sev::Fail } else { Sev::Warn };
                    issues.push(Issue {
                        sev,
                        kind: "duration_mismatch",
                        start: dur.min(adur),
                        end: dur.max(adur),
                        msg: format!(
                            "audio lasts {adur:.3} s, video {dur:.3} s: the audio {} {:.3} s {}",
                            if gap > 0.0 { "runs" } else { "stops" },
                            gap.abs(),
                            if gap > 0.0 { "past the last frame" } else { "before the last frame" }
                        ),
                    });
                }
                audio_json = a;
            }
        }
    }

    issues.sort_by(|a, b| b.sev.cmp(&a.sev).then(a.start.total_cmp(&b.start)));
    let status = match issues.iter().map(|i| i.sev).max() {
        Some(Sev::Fail) => "FAIL",
        Some(Sev::Warn) => "WARN",
        None => "PASS",
    };
    if brief {
        let cfr = (0..=n).all(|k| (t(k) - k as f64 / fps).abs() < 1e-6);
        let (frames, times) = repeat_ranges(&all_runs, cfr, t);
        let mut result = json!({"status":status,"repeat_frames":frames,"repeat_s":times,"repeat_runs":all_runs.len(),"repeated_frames":total_repeats});
        if clock_drift {
            result["edit_clock_drift_s"] = json!(drift);
        }
        if n != src.frames() {
            result["frames_decoded"] = json!(n);
            result["frames_expected"] = json!(src.frames());
        }
        if cfr {
            result["fps"] = json!(fps);
        }
        if !black_spans.is_empty() {
            result["black"] = json!(black_spans);
        }
        if !freezes.is_empty() {
            result["freeze"] = json!(freezes);
        }
        if o.no_audio {
            result["audio_skipped"] = json!(true);
        }
        if let Some(spans) = audio_json.get("silences") {
            result["silences_s"] = spans.clone();
        }
        for (sev, key) in [(Sev::Fail, "fail"), (Sev::Warn, "warn")] {
            let entries: Vec<_> = issues.iter().filter(|i| i.sev == sev).map(|i| json!([i.kind, r3(i.start), r3(i.end)])).collect();
            if !entries.is_empty() {
                result[key] = json!(entries);
            }
        }
        if let Some(issue) = issues.iter().find(|i| i.kind == "audio_error") {
            result["audio_error"] = json!(issue.msg);
        }
        if let Some(d) = details {
            result["repeat_details"] = d;
        }
        // A finished check (whatever its verdict) publishes its events.
        if let Some(e) = events {
            e.commit()?;
        }
        return Ok(result);
    }
    let mut m = json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "path": o.video.canonicalize().unwrap_or(o.video.clone()).to_string_lossy(),
        "status": status,
        "issues": issues.iter().map(|i| json!({"severity": if i.sev == Sev::Fail { "fail" } else { "warn" }, "kind": i.kind, "start_s": r3(i.start), "end_s": r3(i.end), "message": i.msg})).collect::<Vec<_>>(),
        "video": {"duration_s": r3(dur), "fps": (fps * 1000.0).round() / 1000.0, "width": src.width, "height": src.height, "frames": src.frames(), "frames_decoded": n, "codec": meta.codec, "black_s": r3(black_total), "repeat_runs":all_runs.len(),"repeated_frames":total_repeats,"short_run_repeated_frames":repeated, "flashes": p.glitches.len()},
        "audio": audio_json,
        "units": "Times in seconds from the first frame. status: FAIL if any issue has severity fail, WARN if any has severity warn, else PASS. Look at an issue with `retina inspect --window <start_s>..<end_s>` or `retina sheet --window`.",
    });
    if let Some(d) = details {
        m["repeat_details"] = d;
    }
    if let Some(e) = events {
        e.commit()?;
    }
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    Ok(m)
}

/// Short repeats must recur and reach 3% of active frame intervals to warrant a warning.
fn judder_warning(runs: usize, repeated: usize, moving: usize) -> bool {
    runs >= 5 && moving > 0 && repeated as f64 / (moving + repeated) as f64 >= 0.03
}

#[test]
fn judder_requires_recurrent_repeats_and_active_motion() {
    assert!(judder_warning(5, 6, 194));
    assert!(!judder_warning(5, 6, 195));
    assert!(!judder_warning(4, 20, 20));
    assert!(!judder_warning(5, 6, 0));
}

pub fn qa_text(v: &Value) -> String {
    let mut s = format!("{}  {}\n", v["status"].as_str().unwrap_or(""), v["path"].as_str().unwrap_or(""));
    for i in v["issues"].as_array().into_iter().flatten() {
        s += &format!(
            "  {:<4} {:<18} {:>8.3}s..{:<8.3}s {}\n",
            i["severity"].as_str().unwrap_or(""),
            i["kind"].as_str().unwrap_or(""),
            i["start_s"].as_f64().unwrap_or(0.0),
            i["end_s"].as_f64().unwrap_or(0.0),
            i["message"].as_str().unwrap_or("")
        );
    }
    if v["issues"].as_array().is_none_or(|a| a.is_empty()) {
        s += "  no issue found\n";
    }
    if v["repeat_details"].is_object() {
        s += &crate::repeats::text(&v["repeat_details"]);
    }
    s + &format!("  ({} ms)\n", v["elapsed_ms"])
}

/// Exit status for a QA verdict: 0 PASS or WARN, 3 FAIL.
pub fn exit_code(v: &Value) -> i32 {
    if v["status"] == "FAIL" {
        3
    } else {
        0
    }
}
