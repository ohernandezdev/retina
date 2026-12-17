//! Video plumbing on the native decoder: probe, decode passes, exact-frame fetch, scene scores.
//! No external programs are run.

use crate::backend::VideoSource;
use crate::media::decode::Video;
use crate::media::frame::{self, Yuv};
use crate::util::Rgb;
use anyhow::{bail, Result};
use std::path::Path;

/// Container and codec facts that the analysis does not need but `retina info` reports.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub codec: String,
    pub profile: String,
    pub pix_fmt: String,
    pub bit_rate: Option<u64>,
    /// Display rotation in degrees (0, 90, 180, 270), already applied to width and height.
    pub rotation: i32,
    /// The track matrix mirrors the picture (flipped left to right before the rotation),
    /// already applied to every frame.
    pub mirrored: bool,
    /// "mp4" or the Matroska doc type ("webm", "matroska").
    pub container: String,
}

/// Read stream geometry plus the frame table (timestamps and key-frame flags). No decode.
pub fn probe(path: &Path) -> Result<VideoSource> {
    Ok(probe_full(path)?.0)
}

/// [`probe`] plus codec facts. Width and height are the displayed ones (rotation applied).
pub fn probe_full(path: &Path) -> Result<(VideoSource, Meta)> {
    let v = Video::open(path)?;
    Ok(source_of(&v, path))
}

pub fn source_of(v: &Video, path: &Path) -> (VideoSource, Meta) {
    let t = v.track();
    let ts = t.timescale.max(1) as f64;
    // The most common sample duration gives the nominal rate; the frame table the measured one.
    let mut counts: std::collections::HashMap<u32, usize> = Default::default();
    for s in &t.samples {
        *counts.entry(s.duration).or_default() += 1;
    }
    let nominal = counts.iter().max_by_key(|(d, c)| (**c, **d)).map(|(d, _)| ts / (*d).max(1) as f64).filter(|r| r.is_finite() && *r > 0.0);
    let media = t.media_duration_s();
    let avg = (media > 0.0).then(|| t.samples.len() as f64 / media);
    let n = v.pts.len();
    let span = v.pts[n - 1] - v.pts[0];
    let measured = (n > 1 && span > 0.0).then(|| (n - 1) as f64 / span);
    // Matroska times are usually in milliseconds: frame durations alternate (41/42 ms at 24
    // fps), so the measured rate is used, snapped to a standard rate when it is that close.
    let mkv = v.mp4.container != "mp4";
    let fps = match (nominal, avg, measured) {
        (_, _, Some(m)) if mkv => snap_rate(m),
        (Some(r), _, Some(m)) if (r / m - 1.0).abs() < 0.05 => r,
        (_, Some(a), Some(m)) if (a / m - 1.0).abs() < 0.05 => a,
        (_, _, Some(m)) => m,
        (Some(r), _, None) => r,
        (None, Some(a), None) => a,
        _ => 30.0,
    };
    // Millisecond-rounded times (Matroska, or an MP4 remuxed from it) make the most common
    // frame duration wrong (42 ms at 24 fps gives 23.81): a standard rate within 0.3 % of the
    // measured one wins over a nominal rate that is further off.
    let fps = match measured.map(snap_rate) {
        Some(s) if measured != Some(s) && (fps / s - 1.0).abs() > 0.002 => s,
        _ => fps,
    };
    let bytes: u64 = t.samples.iter().map(|s| s.size as u64).sum();
    let meta = Meta {
        codec: v.codec.name().into(),
        profile: v.info.profile.clone(),
        pix_fmt: v.info.pix_fmt(),
        bit_rate: (media > 0.0).then(|| (bytes as f64 * 8.0 / media) as u64),
        rotation: v.rotation,
        mirrored: v.mirror,
        container: v.mp4.container.clone(),
    };
    (
        VideoSource {
            path: path.to_path_buf(),
            width: v.width,
            height: v.height,
            fps,
            pts: v.pts.clone(),
            end_s: Some(presentation_end(t, v.mp4.movie_timescale, v.pts[v.frames() - 1]) - v.pts[0]),
            key: v.key.clone(),
        },
        meta,
    )
}

/// A rate within 0.3 % of a common frame rate, as the nearest such rate.
fn snap_rate(r: f64) -> f64 {
    const RATES: [f64; 23] = [
        5.0,
        6.0,
        8.0,
        10.0,
        12.0,
        12.5,
        15.0,
        16.0,
        20.0,
        23.976_023_976,
        24.0,
        25.0,
        29.970_029_97,
        30.0,
        48.0,
        50.0,
        59.940_059_94,
        60.0,
        72.0,
        90.0,
        100.0,
        120.0,
        144.0,
    ];
    RATES.iter().copied().filter(|c| (r / c - 1.0).abs() < 0.003).min_by(|a, b| (r / a - 1.0).abs().total_cmp(&(r / b - 1.0).abs())).unwrap_or(r)
}

/// Decode every frame as 8-bit full-range luma, area-downscaled to `w × h`, and call
/// `f(index, plane)` in display order.
pub fn decode_gray(path: &Path, w: usize, h: usize, mut f: impl FnMut(usize, &[u8])) -> Result<usize> {
    let v = Video::open(path)?;
    let full = v.info.full_range;
    let want: Vec<usize> = (0..v.frames()).collect();
    let n = v.decode(&want, w * h, |_, p| frame::gray(p, full, w, h), |d, g| f(d, &g))?;
    if n == 0 {
        bail!("no frame of {} could be decoded", path.display());
    }
    Ok(n)
}

/// Decode every frame as limited-range planar YUV 4:2:0, area-downscaled to `w × h` (both
/// even), and call `f(index, y, u, v)`. With `window`, only the frames from `start` seconds
/// (after the first frame) on, at most `count` of them, indexed from 0.
pub fn decode_yuv(path: &Path, w: usize, h: usize, window: Option<(f64, usize)>, f: impl FnMut(usize, &[u8], &[u8], &[u8])) -> Result<usize> {
    let v = Video::open(path)?;
    let frames = window.map(|(start, count)| {
        let t0 = v.pts[0];
        (v.pts.partition_point(|&t| t - t0 < start - 1e-6), count)
    });
    yuv_of(&v, w, h, frames, f)
}

/// [`decode_yuv`] with the window given in frames: `count` frames from frame `first` on.
/// Frame numbers select by index, whatever the times of the frames.
pub fn decode_yuv_frames(path: &Path, w: usize, h: usize, frames: Option<(usize, usize)>, f: impl FnMut(usize, &[u8], &[u8], &[u8])) -> Result<usize> {
    yuv_of(&Video::open(path)?, w, h, frames, f)
}

fn yuv_of(v: &Video, w: usize, h: usize, frames: Option<(usize, usize)>, mut f: impl FnMut(usize, &[u8], &[u8], &[u8])) -> Result<usize> {
    let full = v.info.full_range;
    let (first, count) = match frames {
        Some((first, count)) => (first.min(v.frames()), count.min(v.frames().saturating_sub(first))),
        None => (0, v.frames()),
    };
    let want: Vec<usize> = (first..first + count).collect();
    v.decode(&want, w * h * 3 / 2, |_, p| frame::yuv420(p, full, w, h), |d, y: Yuv| f(d - first, &y.y, &y.u, &y.v))
}

/// [`decode_yuv`] over the whole video, handing each frame over as an owned [`Yuv`].
pub fn decode_yuv_owned(path: &Path, w: usize, h: usize, f: impl FnMut(usize, Yuv)) -> Result<usize> {
    decode_yuv_owned_from(&Video::open(path)?, w, h, f)
}

pub(crate) fn decode_yuv_owned_from(v: &Video, w: usize, h: usize, f: impl FnMut(usize, Yuv)) -> Result<usize> {
    let full = v.info.full_range;
    let scaler = frame::Yuv420Scaler::new(v.width as usize, v.height as usize, w, h);
    let want: Vec<usize> = (0..v.frames()).collect();
    v.decode(&want, w * h * 3 / 2, |_, p| scaler.apply(p, full), f)
}

/// [`decode_yuv_owned_from`] over the display frames `[first, end)`, with `tap` run on the
/// decoder's threads on each picture as the decoder made it (for exact comparisons).
/// `tap_bytes` is about what each tapped result holds, for the decoder's memory budget.
pub(crate) fn decode_yuv_tapped<T: Send>(
    v: &Video,
    w: usize,
    h: usize,
    (first, end): (usize, usize),
    tap_bytes: usize,
    tap: impl Fn(&crate::media::decode::NativeView) -> T + Sync,
    mut f: impl FnMut(usize, Yuv, T),
) -> Result<usize> {
    let full = v.info.full_range;
    let scaler = frame::Yuv420Scaler::new(v.width as usize, v.height as usize, w, h);
    let want: Vec<usize> = (first.min(v.frames())..end.min(v.frames())).collect();
    v.decode_tapped(
        &want,
        w * h * 3 / 2 + tap_bytes,
        |_, p, n| (scaler.apply(p, full), tap(n)),
        |d, (y, t)| {
            f(d, y, t);
            true
        },
    )
}

/// Bytes of a picture's visible samples (with alpha and high bit depth), for memory budgets.
pub(crate) fn native_bytes(v: &Video) -> usize {
    let (w, h) = (v.info.width as usize, v.info.height as usize);
    let bps = if v.info.bit_depth > 8 { 2 } else { 1 };
    (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) * bps + if v.track().adds.is_empty() { 0 } else { w * h }
}

/// Fetch frames by index at native resolution. `frames` must be sorted and unique.
pub fn fetch_frames(src: &VideoSource, frames: &[u32]) -> Result<Vec<Rgb>> {
    if frames.is_empty() {
        return Ok(vec![]);
    }
    let v = Video::open(&src.path)?;
    let (full, matrix) = (v.info.full_range, v.info.matrix);
    let last = v.frames() - 1;
    let want: Vec<usize> = {
        let mut w: Vec<usize> = frames.iter().map(|&f| (f as usize).min(last)).collect();
        w.dedup();
        w
    };
    let mut got: std::collections::HashMap<usize, Rgb> = Default::default();
    v.decode(
        &want,
        v.width as usize * v.height as usize * 3,
        |_, p| frame::to_rgb(p, full, matrix),
        |d, img| {
            got.insert(d, img);
        },
    )?;
    frames
        .iter()
        .map(|&f| {
            let d = (f as usize).min(last);
            got.get(&d)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("frame {f} of {} could not be decoded: the file may be truncated or damaged", src.path.display()))
        })
        .collect()
}

/// Exclusive presentation endpoint. With reordering, the decode delta on
/// the last visible picture may belong to a different display interval.
/// An edit can hold that picture until its end, within available media.
pub(crate) fn presentation_end(t: &crate::media::mp4::Track, movie_ts: u32, last: f64) -> f64 {
    let ts = t.timescale.max(1) as f64;
    if let Some(end) = t.display_end {
        return end as f64 / ts;
    }
    // Unedited tracks (including Matroska) can contain invisible frames
    // beyond the displayed timeline.
    if t.edits.is_empty() {
        return t.samples.iter().filter(|s| !s.hidden).max_by_key(|s| s.cts).map_or(last, |s| last + s.duration as f64 / ts);
    }
    let media_end = t.media_end();
    // A picture exactly on a seam belongs to the following edit. Its
    // integer-clock start is more reliable than adding two rounded seconds.
    for e in crate::media::mp4::segments(t, movie_ts).into_iter().rev() {
        if let Some(mt) = e.media {
            if last >= e.start && last < e.start + e.dur {
                return e.start + e.dur.min(media_end.saturating_sub(mt) as f64 / ts);
            }
        }
    }
    media_end as f64 / ts
}
