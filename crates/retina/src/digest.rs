//! `retina analyze`: one pass over the video, then a manifest and a few images inside a token
//! budget.
//!
//! The overview is one or two sheets: a contact sheet of the shots (a video with cuts), a
//! transcript of the steady states (a terminal, a chat, a document that fills up), or a
//! contact sheet of evenly spaced moments (anything else). The detail is one small image per
//! event that matters, with what was there before and after where that helps.

use crate::backend::{AnalysisConfig, ComputeBackend, ExportRequest, Mode, VideoSource};
use crate::compiler::saliency;
use crate::cpu::CpuBackend;
use crate::events::{EventKind, Params, TrackerOutput};
use crate::fast::{self, Content, Scan};
use crate::product::{absolute, export, ffmpeg_1fps_tokens, place, reconcile, start_clean, text_tokens, write_index, xywh, MIN_BUDGET};
use crate::profile::Profile;
use crate::sheet::{self, Tile};
use crate::talk::{self, Slide};
use crate::util::{Rect, Rgb};
use crate::video::{self, Meta};
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Instant;

/// Events listed in the manifest without an image of their own.
const MAX_UNPICTURED: usize = 20;
const MAX_GLOBAL_EVENTS: usize = 6;
const MAX_STUTTERS: usize = 20;
/// Stretches without a tile that the manifest lists; the rest are counted.
const MAX_UNCOVERED: usize = 8;
/// Images of single events. An agent reads one or two sheets and a few of these; more of
/// them would only be skipped, and their entries cost manifest tokens.
const MAX_CROPS: usize = 12;
/// Candidates that get the careful treatment (persistence, merging); the rest only count.
const TOP: usize = 300;
/// Tiles on one contact sheet of evenly spaced moments: four columns, three rows.
const SHEET_TILES: usize = 12;
/// Most tiles on one sheet of shots or states: four columns, four rows.
const MAX_SHEET_TILES: usize = 16;
const MAX_SHEETS: usize = 4;
/// A transcript sheet is as tall as a model reads without shrinking it.
const TRANSCRIPT_H: u32 = 1500;
const MAX_TRANSCRIPT_SHEETS: usize = 6;

pub struct AnalyzeOpts {
    pub video: PathBuf,
    pub out: PathBuf,
    /// `None`: chosen from the length of the video.
    pub budget: Option<u32>,
    /// `None` is `auto`.
    pub content: Option<Content>,
    pub motion: bool,
    pub cost: Profile,
    /// Also write the audio track as 16-bit PCM WAV here.
    pub extract_wav: Option<PathBuf>,
    /// Scanner settings; the default is the shipped one.
    pub tuning: fast::Tuning,
    /// Every frame, or only key frames (a long video).
    pub scan: ScanMode,
    /// `--repeat-details` (needs every frame).
    pub repeat: Option<crate::repeats::Request>,
}

/// How `analyze` reads the video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanMode {
    /// Key frames from [`LONG_VIDEO_S`] on (unless `--motion`, `--profile ui` or
    /// `--profile gameplay`), every frame below.
    Auto,
    /// Every frame: events, exact cuts, stutters.
    Full,
    /// Only key frames (and a frame now and then where they are far apart): minutes faster
    /// on a long video, without events, exact cuts or stutters.
    Keys,
}

impl ScanMode {
    pub fn parse(s: &str) -> Option<ScanMode> {
        match s {
            "auto" => Some(ScanMode::Auto),
            "full" => Some(ScanMode::Full),
            "keys" | "keyframes" => Some(ScanMode::Keys),
            _ => None,
        }
    }
}

/// From this length on, `--scan auto` reads only the key frames: a full scan of a 50-minute
/// 720p video takes minutes, and a default budget shows a few dozen tiles of it anyway.
pub const LONG_VIDEO_S: f64 = 900.0;

/// Something that happened: a candidate for the manifest's `events` and for an image.
#[derive(Clone, Debug)]
struct Cand {
    f_start: u32,
    /// Last frame, inclusive.
    f_end: u32,
    /// The frame that shows it.
    frame: u32,
    bbox: Rect,
    kind: &'static str,
    score: f64,
    /// The change is still there when the video ends.
    persistent: bool,
    /// Occurrences merged into this entry.
    count: u32,
    color: Option<&'static str>,
    /// Picture-wide: listed, never cropped.
    global: bool,
    /// Shown on this transcript sheet (an index into `Prep::transcripts`) instead of an image
    /// of its own.
    sheet: Option<usize>,
    /// Found by the appearance detector, whose boxes are cut to its 8-pixel cells.
    onset: bool,
}

#[derive(Clone)]
enum Pic {
    Frame,
    Crop(Rect),
    /// The same region on several frames, with a word for each.
    Panels(Rect, Vec<(u32, &'static str)>),
    /// Tiles, the number of columns, and the width of a tile when it is not the widest that
    /// fits.
    Grid(Vec<Tile>, usize, Option<u32>),
    /// Index into the transcripts rendered during preparation.
    Transcript(usize),
}

#[derive(Clone)]
struct Img {
    pic: Pic,
    frame: u32,
    w: u32,
    h: u32,
    tokens: u32,
    /// Index into the plan's events.
    event: Option<usize>,
    /// `keyframe`, `crop`, `title`, `shots`, `slides`, `states`, `timeline` or `transcript`.
    kind: &'static str,
}

/// Everything that does not depend on the budget.
struct Prep {
    end: f64,
    cands: Vec<Cand>,
    /// Candidates beyond [`TOP`], which are never listed.
    uncounted: usize,
    /// `(first frame, last frame, representative frame)`.
    shots: Vec<(u32, u32, u32)>,
    sheets: Vec<Img>,
    transcripts: Vec<sheet::Transcript>,
    stutters: Vec<(u32, u32)>,
    /// `repeat_details`, when asked for.
    repeat_details: Option<Value>,
    /// The event file of `--repeat-events`, published when the whole command succeeded.
    repeat_events: Option<crate::repeats::Pending>,
    discontinuities: Vec<crate::continuity::Change>,
    /// Last displayed frame for endpoint questions.
    final_state: Option<u32>,
    tail_changed: bool,
    content: Content,
    notes: Vec<String>,
    /// A presentation: its sheets are laid out when the budget is known.
    talk: Option<Talk>,
    /// What the overview promises a tile for, `(first frame, last frame)` each: the shots,
    /// the steady states or the pictures of a talk. Empty for a timeline or a transcript.
    units: Vec<(u32, u32)>,
    unit: &'static str,
    /// Read at key frames only ([`ScanMode::Keys`]).
    sampled: Option<Sampled>,
    /// The smallest budget that shows every tile, when the one used does not.
    full_budget: Option<u32>,
}

/// What a key-frame scan read.
#[derive(Clone, Debug)]
struct Sampled {
    /// Frames read: key frames, and filler frames where key frames are far apart.
    frames: usize,
    fillers: usize,
    /// Mean seconds between frames read.
    spacing_s: f64,
    /// Neighbouring frames read that differ: the picture changed in between.
    changes: usize,
}

/// How a presentation is shown ([`crate::talk`]).
struct Talk {
    /// Every frame worth a tile, in time order.
    slides: Vec<Slide>,
    pictures: Vec<(u32, u32)>,
    /// Slide changes that are not cuts.
    steps: usize,
    /// Columns of the sheets after the first.
    cols: usize,
    /// Recommended image allowance per page, including any enlarged title.
    parity: u32,
    /// One page per sixteen shots, capped at the four-image recommendation limit.
    pages: usize,
    tile_w: u32,
    /// The frame that shows the title card, when the video opens on one.
    title: Option<u32>,
    /// The first screen with text is an ordinary slide or screen: the video does not start
    /// at the opening of the talk.
    midway: bool,
    /// That screen enlarged, when its text is too small in a tile.
    zoom: Option<Img>,
    /// Height of the small text in source pixels and in a tile, when a tile cannot show it.
    small: Option<(u32, f64)>,
    /// How far into the video the title was looked for, seconds.
    searched_s: f64,
}

struct Limits {
    tokens: u32,
    overhead: u32,
    max_crops: usize,
    max_sheets: usize,
    extra: usize,
}

struct Plan {
    events: Vec<Cand>,
    images: Vec<Img>,
    dropped: usize,
    /// No whole sheet fit: one smaller sheet of `(shown, all)` tiles stands in for them.
    reduced: Option<(usize, usize)>,
}

fn secs(src: &VideoSource, f: u32) -> f64 {
    (fast::time_of(src, (f as usize).min(src.frames().saturating_sub(1))) * 1000.0).round() / 1000.0
}

/// Time at which frame `f` stops being shown.
fn end_secs(src: &VideoSource, f: u32) -> f64 {
    let f = (f as usize).min(src.frames().saturating_sub(1));
    (fast::time_of(src, f + 1) * 1000.0).round() / 1000.0
}

fn duration(src: &VideoSource) -> f64 {
    end_secs(src, src.frames().saturating_sub(1) as u32)
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.intersect(b).area() * 10 >= 3 * a.area().min(b.area()).max(1)
}

// ---- candidates ----

/// Candidates of the default selector, best first.
fn fast_cands(src: &VideoSource, scan: &Scan) -> Vec<Cand> {
    let flash = (0.3 * src.fps).round().max(1.0) as u32;
    let mut out: Vec<Cand> = scan
        .regions
        .iter()
        .map(|r| {
            let is_flash = r.f_strong_end - r.f_start < flash;
            Cand {
                f_start: r.f_start,
                f_end: if is_flash { r.f_strong_end } else { r.f_end },
                frame: r.frame,
                bbox: r.bbox,
                kind: if is_flash { "flash" } else { "change" },
                score: r.score as f64,
                persistent: false,
                count: 1,
                color: None,
                global: false,
                sheet: None,
                onset: false,
            }
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

/// Candidates of the appearance detector, best first: content that was nowhere nearby in the
/// previous frame, from its appearance to its disappearance at the same place.
fn onset_cands(src: &VideoSource, scan: &Scan) -> Vec<Cand> {
    let flash = (0.3 * src.fps).round().max(1.0) as u32;
    let mut out: Vec<Cand> = scan
        .onsets
        .iter()
        .map(|r| {
            let kind = if r.f_end - r.f_start < flash { "flash" } else { "change" };
            Cand {
                f_start: r.f_start,
                f_end: r.f_end,
                frame: r.frame,
                bbox: r.bbox,
                kind,
                score: r.score as f64,
                persistent: false,
                count: 1,
                color: None,
                global: false,
                sheet: None,
                onset: true,
            }
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

/// A change that the background model took in after its one-second hold either stays to the
/// end of the video or until the same place changes again.
fn resolve_persistence(src: &VideoSource, scan: &Scan, cands: &mut [Cand]) {
    let second = src.fps.round().max(2.0) as u32;
    let last = scan.frames.saturating_sub(1);
    for c in cands.iter_mut().filter(|c| c.kind == "change") {
        let len = c.f_end - c.f_start + 1;
        if len < second || len > second + 3 {
            continue;
        }
        let next = scan.regions.iter().filter(|r| r.f_start > c.f_end && overlap(&r.bbox, &c.bbox)).map(|r| r.f_start).min();
        match next {
            Some(f) => c.f_end = f - 1,
            None => (c.f_end, c.persistent) = (last, true),
        }
    }
}

/// The same place changing again and again (a spinner, a caret, a counter) is one entry.
fn merge_recurring(cands: Vec<Cand>) -> Vec<Cand> {
    let mut groups: Vec<Vec<Cand>> = vec![];
    for c in cands {
        match groups.iter_mut().find(|g| !c.persistent && !c.global && !g[0].persistent && !g[0].global && g[0].bbox.iou(&c.bbox) >= 0.5) {
            Some(g) => g.push(c),
            None => groups.push(vec![c]),
        }
    }
    let mut out: Vec<Cand> = groups
        .into_iter()
        .flat_map(|g| {
            if g.len() < 3 {
                return g;
            }
            // Best first within the group, since the input was sorted.
            let mut m = g[0].clone();
            m.kind = "recurring";
            m.count = g.len() as u32;
            m.f_start = g.iter().map(|c| c.f_start).min().unwrap_or(m.f_start);
            m.f_end = g.iter().map(|c| c.f_end).max().unwrap_or(m.f_end);
            m.score *= 0.3;
            vec![m]
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

/// Candidates of the motion estimator, best first.
fn motion_cands(src: &VideoSource, res: &TrackerOutput) -> Vec<Cand> {
    let flash = (0.3 * src.fps).round().max(1.0) as u32;
    let last_frame = res.frames.len().saturating_sub(1) as u32;
    let (w, h) = (src.width as i32, src.height as i32);
    let mut out: Vec<Cand> = res
        .events
        .iter()
        .map(|e| {
            let last = e.f_end.saturating_sub(1).max(e.f_start);
            let inside = e.crop_bbox.x0 > w / 25 && e.crop_bbox.y0 > h / 25 && e.crop_bbox.x1 < w - w / 25 && e.crop_bbox.y1 < h - h / 25;
            // Under a moving camera the tracker sees the frame on which something changed, not
            // how long it stayed. A one-off change away from the edges is what a pop-in, a
            // pop-out or a broken frame looks like.
            let sudden = e.mode == Mode::Moving
                && e.kind == EventKind::AppearanceChange
                && e.repeats <= 2
                && e.recurrence < 0.05
                && inside
                && e.crop_bbox.w().min(e.crop_bbox.h()) >= 40;
            let kind = match e.kind {
                EventKind::GlobalChange => "scene_change",
                EventKind::ObjectMotion => "motion",
                EventKind::AppearanceChange if sudden => "sudden_change",
                EventKind::AppearanceChange if last - e.f_start < flash => "flash",
                EventKind::AppearanceChange => "change",
            };
            let stays = e.persistent && e.mode == Mode::Static && kind == "change";
            Cand {
                f_start: e.f_start,
                f_end: if stays { last_frame } else { last },
                frame: e.crop_frame.min(last_frame),
                bbox: e.crop_bbox,
                kind,
                score: saliency(e, 1.0) * if sudden { 1.5 } else { 1.0 },
                persistent: stays,
                count: 1,
                color: None,
                global: e.kind == EventKind::GlobalChange,
                sheet: None,
                onset: false,
            }
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

fn same_event(a: &Cand, b: &Cand) -> bool {
    a.f_start <= b.f_end + 3 && b.f_start <= a.f_end + 3 && overlap(&a.bbox, &b.bbox)
}

/// Two ranked lists into one, alternating, without duplicates. Scores are replaced by ranks,
/// since the two selectors score on different scales.
fn interleave(a: Vec<Cand>, b: Vec<Cand>) -> Vec<Cand> {
    interleave_by(a, b, same_event)
}

/// The same thing shown the same way: overlapping, and each one's image inside the other's
/// frames. An appearance inside a long background change whose image is taken elsewhere in
/// time is not a duplicate of it.
fn same_shown(a: &Cand, b: &Cand) -> bool {
    same_event(a, b) && (a.f_start..=a.f_end).contains(&b.frame) && (b.f_start..=b.f_end).contains(&a.frame)
}

fn interleave_by(a: Vec<Cand>, b: Vec<Cand>, same: fn(&Cand, &Cand) -> bool) -> Vec<Cand> {
    let same_event = same;
    let mut out: Vec<Cand> = vec![];
    let (mut ia, mut ib) = (a.into_iter(), b.into_iter());
    loop {
        let (x, y) = (ia.next(), ib.next());
        if x.is_none() && y.is_none() {
            break;
        }
        for c in [x, y].into_iter().flatten() {
            if !out.iter().any(|o| same_event(o, &c)) {
                out.push(c);
            }
        }
    }
    let n = out.len() as f64;
    for (k, c) in out.iter_mut().enumerate() {
        c.score = (100.0 * (n - k as f64) / n).round();
    }
    out
}

/// Colour events go to the top. A blob of a colour that was not there and is gone within
/// 0.3 s is a colour flash (a missing texture, a wrong palette, a red error banner); one that
/// stays, away from the picture's edge, is something that popped in instead of entering.
fn add_color_events(src: &VideoSource, scan: &Scan, content: Content, cands: &mut Vec<Cand>) {
    let all: Vec<&crate::watch::ColorEvent> = scan.watch.colors.iter().collect();
    // The same colour coming and going over and over is flicker (fire, water, a strobe,
    // syntax highlighting), not a glitch.
    let window = (2.0 * src.fps) as u32;
    let calm = |c: &crate::watch::ColorEvent| all.iter().filter(|o| o.color == c.color && o.f_start.abs_diff(c.f_start) <= window).count() < 3;
    let mut flashes: Vec<&crate::watch::ColorEvent> = all.iter().copied().filter(|c| c.f_end.is_some() && c.cells >= 6 && calm(c)).collect();
    flashes.sort_by_key(|c| std::cmp::Reverse(c.cells));
    flashes.truncate(6);
    // Pop-in is a gameplay defect; in an interface a thing that appears is an ordinary change.
    let mut pops: Vec<&crate::watch::ColorEvent> =
        if content.screen() { vec![] } else { all.iter().copied().filter(|c| c.f_end.is_none() && c.cells >= 8 && calm(c)).collect() };
    pops.sort_by_key(|c| std::cmp::Reverse(c.cells));
    pops.truncate(3);
    let top = cands.iter().map(|c| c.score).fold(0.0, f64::max);
    let last = scan.frames.saturating_sub(1);
    let events = flashes.iter().map(|c| (c, "color_flash", 2.0 * top + 100.0)).chain(pops.iter().map(|c| (c, "pop_in", 1.5 * top + 50.0)));
    for (k, (c, kind, base)) in events.enumerate() {
        let (s, e) = (c.f_start, c.f_end.or(c.until).unwrap_or(last));
        let stays = c.f_end.is_none() && c.until.is_none();
        let mut probe = Cand {
            f_start: s,
            f_end: e,
            frame: s,
            bbox: c.bbox,
            kind,
            score: base - k as f64,
            persistent: stays,
            count: 1,
            color: Some(c.color),
            global: false,
            sheet: None,
            onset: false,
        };
        // The region tracker measures the box to the pixel, the colour grid to 8 analysis
        // pixels: keep the tracker's box when it saw the same thing.
        if let Some(o) = cands
            .iter()
            .filter(|o| !o.global && !o.onset && o.sheet.is_none() && o.f_start.abs_diff(s) <= 1 && overlap(&o.bbox, &probe.bbox))
            .min_by_key(|o| o.bbox.area())
        {
            if o.bbox.area() <= 4 * probe.bbox.area().max(1) {
                probe.bbox = o.bbox;
            }
        }
        cands.retain(|o| !(same_event(o, &probe) && o.f_end - o.f_start <= window.max(probe.f_end - probe.f_start)));
        cands.push(probe);
    }
    cands.sort_by(|a, b| b.score.total_cmp(&a.score));
}

/// Flashes that start on the same frame next to each other (a dialog's parts, a glyph run,
/// a burst of particles) are one entry with one image.
fn merge_simultaneous(cands: Vec<Cand>) -> Vec<Cand> {
    let mut out: Vec<Cand> = vec![];
    for c in cands {
        let near = |o: &Cand| {
            let u = o.bbox.union(&c.bbox);
            o.kind == "flash"
                && c.kind == "flash"
                && o.f_start.abs_diff(c.f_start) <= 1
                && u.w() <= 640
                && u.h() <= 400
                && u.area() <= 4 * (o.bbox.area() + c.bbox.area())
        };
        match out.iter_mut().find(|o| near(o)) {
            Some(o) => {
                o.bbox = o.bbox.union(&c.bbox);
                o.f_end = o.f_end.max(c.f_end);
                o.count += c.count;
            }
            None => out.push(c),
        }
    }
    out
}

// ---- overview ----

fn shots(src: &VideoSource, scan: &Scan) -> Vec<(u32, u32, u32)> {
    let n = scan.frames;
    if scan.watch.cuts.is_empty() || n == 0 {
        return vec![];
    }
    let mut bounds = vec![0];
    bounds.extend(scan.watch.cuts.iter().copied().filter(|&f| f > 0 && f < n));
    bounds.push(n);
    bounds
        .windows(2)
        .map(|b| {
            let (s, e) = (b[0], b[1] - 1);
            (s, e, sharpest(src, scan, s + (e - s) * 35 / 100, s, e))
        })
        .collect()
}

/// The sharpest frame within a quarter second of `f`, inside `[lo, hi]`.
fn sharpest(src: &VideoSource, scan: &Scan, f: u32, lo: u32, hi: u32) -> u32 {
    sharpest_within(scan, f, ((0.25 * src.fps) as u32).max(1), lo, hi)
}

/// The sharpest frame within `win` frames of `f`, inside `[lo, hi]`; ties go to `f`.
fn sharpest_within(scan: &Scan, f: u32, win: u32, lo: u32, hi: u32) -> u32 {
    let (a, b) = (f.saturating_sub(win).max(lo), (f + win).min(hi));
    let s = |x: u32| scan.sharp.get(x as usize).copied().unwrap_or(0.0);
    (a..=b).fold(f.clamp(a, b), |best, x| if s(x) > s(best) * 1.02 { x } else { best })
}

fn grid_img(src: &VideoSource, cost: Profile, tiles: Vec<Tile>, kind: &'static str) -> Img {
    grid_img_cols(src, cost, tiles, kind, 4)
}

fn grid_img_cols(src: &VideoSource, cost: Profile, tiles: Vec<Tile>, kind: &'static str, cols: usize) -> Img {
    grid_img_at(src, cost, tiles, kind, cols, None)
}

fn grid_img_at(src: &VideoSource, cost: Profile, tiles: Vec<Tile>, kind: &'static str, cols: usize, tile_w: Option<u32>) -> Img {
    let (w, h, _, _) = sheet::grid_size((src.width, src.height), tiles.len(), cols, tile_w);
    Img { frame: tiles[0].frame, pic: Pic::Grid(tiles, cols, tile_w), w, h, tokens: cost.deliver(w, h).2, event: None, kind }
}

/// The image allowance based on a scene sheet (`scale=390:-2,tile=4x4`), and
/// the widest tile with which Retina's own four-by-four sheet, gaps included, and `reserve`
/// tokens beside it cost no more.
fn overview_budget(src: &VideoSource, cost: Profile, reserve: u32, pages: usize) -> (u32, u32) {
    let fw: u32 = 390;
    let fh = ((fw as f64 * src.height as f64 / src.width.max(1) as f64 / 2.0).round() as u32 * 2).max(2);
    let parity = cost.deliver(4 * fw, 4 * fh).2;
    // The reference counts whole pixels / 750 rounded down, Retina rounds up.
    let parity = if cost == Profile::Pixel { parity.min((16 * fw as u64 * fh as u64 / 750) as u32) } else { parity };
    // Leave room for the agent's text as well as the images. A fixed-price
    // image cannot be made cheaper by shrinking it. With many cuts we can
    // already spread the text cost over several pages.
    let parity = if pages == 1 && cost == Profile::Pixel { parity * 7 / 10 } else { parity };
    let full = |tw: u32| {
        let (w, h, _, _) = sheet::grid_size((src.width, src.height), 16, 4, Some(tw));
        cost.deliver(w, h).2
    };
    let tw = (16..=fw.min(src.width.max(16))).rev().find(|&tw| full(tw) + reserve <= parity).unwrap_or(16);
    (parity, tw)
}

// ---- presentations ----

/// Height of the lower-case letters, in delivered pixels, under which text is not read
/// reliably.
const MIN_TEXT_PX: f64 = 5.0;
/// A compact four-column navigation grid is about 840 pixels wide.
const INDEX_TILE_WIDTH: u32 = 208;
/// Most tokens the enlarged title may cost.
const MAX_ZOOM_TOKENS: u32 = 400;
/// Height of the lower-case letters at which a title is delivered when its tile shows it
/// smaller.
const ZOOM_TEXT_PX: f64 = 10.0;
/// Most frames of a talk that are looked at before any is chosen.
const MAX_LOOKS: usize = 160;
/// Width of the small picture two frames are compared by.
const THUMB_W: usize = 160;

/// Tiles on one sheet of slides with `cols` columns, and the width of a tile: as many rows
/// (four at most) as fit the longest edge a model reads at full size.
fn slide_grid(src: &VideoSource, cols: usize) -> (usize, u32) {
    let (_, _, tw, th) = sheet::grid_size((src.width, src.height), cols, cols, None);
    let rows = (((sheet::MAX_EDGE + 2) / (th + 2)) as usize).clamp(1, 4);
    (cols * rows, tw)
}

/// What a frame shows, as far as choosing tiles needs it: a small greyscale copy to compare
/// it by, and where its text is.
struct Look {
    thumb: Vec<u8>,
    lines: Vec<talk::TextLine>,
    shapes: Vec<talk::LineShape>,
}

impl Look {
    fn text(&self) -> talk::Text<'_> {
        talk::Text { lines: &self.lines, shapes: &self.shapes }
    }
}

fn thumb_h(src: &VideoSource) -> usize {
    ((THUMB_W as f64 * src.height as f64 / src.width.max(1) as f64).round() as usize).max(16)
}

/// Look at `frames` at native size, a few at a time.
fn look(src: &VideoSource, frames: &[u32]) -> Result<Vec<Look>> {
    let th = thumb_h(src);
    let mut out = vec![];
    for chunk in frames.chunks(8) {
        let imgs = video::fetch_frames(src, chunk)?;
        out.extend(
            imgs.par_iter()
                .map(|img| {
                    let y = img.luma();
                    let lines = talk::text_lines(&y, img.w, img.h);
                    let shapes = lines.iter().map(|l| talk::line_shape(&y, img.w, l)).collect();
                    Look { thumb: img.resize(THUMB_W, th).luma(), lines, shapes }
                })
                .collect::<Vec<_>>(),
        );
    }
    Ok(out)
}

/// The opening at two frames a second, for a talk whose settled pictures show no title
/// there: the frames that differ from the one kept before them and show text of that size (a
/// title over moving footage, a card that never held still), twelve at most.
fn dense_opening(src: &VideoSource, scan: &Scan, have: &[u32]) -> Result<Vec<(u32, Look)>> {
    let end = frame_at(src, talk::OPENING_S.min(duration(src))).min(scan.frames.saturating_sub(1));
    let step = ((0.5 * src.fps).round() as u32).max(1);
    let cand: Vec<u32> = (0..).map(|k| step / 2 + k * step).take_while(|&f| f < end).filter(|f| !have.iter().any(|h| h.abs_diff(*f) < step / 2)).collect();
    let th = thumb_h(src);
    let mut kept: Vec<u32> = vec![];
    let mut last: Option<Vec<u8>> = None;
    sheet::fetch(src, &cand, None, THUMB_W as u32, th as u32, |k, img| {
        let y = img.luma();
        if last.as_ref().is_none_or(|l| talk::differs(l, &y, THUMB_W, th)) {
            kept.push(cand[k]);
            last = Some(y);
        }
    })?;
    if kept.len() > 12 {
        kept = (0..12).map(|k| kept[k * kept.len() / 12]).collect();
    }
    let looks = look(src, &kept)?;
    Ok(kept.into_iter().zip(looks).filter(|(_, l)| talk::prominent(&l.lines, src.width, src.height)).collect())
}

/// The title enlarged: the title and the lines set nearly as large, with a margin, at the
/// scale at which the smallest of them is ten pixels tall. `None` when a tile already
/// shows them that large, or when the text covers more than two fifths of the picture.
fn title_zoom(src: &VideoSource, cost: Profile, frame: u32, lines: &[talk::TextLine], tile_scale: f64) -> Option<Img> {
    // The lines that make the card: the title and what is set nearly as large (a name).
    let tall = lines.iter().map(|l| l.height()).max()?;
    let card: Vec<&talk::TextLine> = lines.iter().filter(|l| 5 * l.height() >= 3 * tall || (3 * l.height() >= tall && l.width() >= src.width / 8)).collect();
    let small = card.iter().map(|l| l.height()).min()?;
    if small as f64 * tile_scale >= ZOOM_TEXT_PX {
        return None;
    }
    let mut roi = card
        .iter()
        .map(|l| Rect::new(l.x0 as i32, l.y0 as i32, l.x1 as i32, l.y1 as i32))
        .reduce(|a, b| a.union(&b))?
        .pad(tall as i32)
        .clamp(src.width as i32, src.height as i32);
    // Sparse lower thirds can have an undetected first line or a small
    // byline. Leave room for either, including lines longer than the detected one.
    if lines.len() <= 2 && roi.y0 > src.height as i32 / 2 {
        let side = (src.width / 6) as i32;
        let extra = (3 * tall) as i32;
        roi = Rect::new(roi.x0 - side, roi.y0 - extra, roi.x1 + side, roi.y1 + extra).clamp(src.width as i32, src.height as i32);
    }
    // A screen full of text (an application, a page) is not a card to enlarge: its tile and
    // `inspect` serve it.
    if 5 * roi.area() > 2 * src.width as i64 * src.height as i64 {
        return None;
    }
    let mut z = (ZOOM_TEXT_PX / small as f64).clamp((1.3 * tile_scale).min(1.0), 1.0);
    let size = |z: f64| (((roi.w() as f64 * z).round() as u32).max(16), ((roi.h() as f64 * z).round() as u32).max(16));
    while z > tile_scale && (cost.deliver(size(z).0, size(z).1).2 > MAX_ZOOM_TOKENS || size(z).0.max(size(z).1) > sheet::MAX_EDGE) {
        z *= 0.9;
    }
    if z <= tile_scale {
        return None;
    }
    let (w, h) = size(z);
    Some(Img { pic: Pic::Crop(roi), frame, w, h, tokens: cost.deliver(w, h).2, event: None, kind: "title" })
}

/// Everything about a presentation that does not depend on the budget: its pictures, the
/// frames that show them, the first screen with a title's worth of text in its opening, and
/// how large a tile must be for its text.
fn talk_plan(src: &VideoSource, scan: &Scan, cost: Profile) -> Result<Talk> {
    let dur = duration(src);
    let pictures = talk::pictures(&scan.watch.cuts, &scan.watch.steps, scan.frames, ((0.2 * src.fps) as u32).max(1));
    let all = talk::slides(scan, &pictures, src.fps, &|f| secs(src, f), dur);
    let all = if all.len() > MAX_LOOKS { talk::select(&all, MAX_LOOKS) } else { all };
    // Every candidate is looked at once: the same picture twice in a row (a slide beside a
    // speaker who shifted) is one tile, and the text on each says how large tiles must be.
    let looks = look(src, &all.iter().map(|s| s.frame).collect::<Vec<_>>())?;
    let th = thumb_h(src);
    // One tile for what one frame can show: two frames of one picture that look alike, the
    // same text beside a speaker who moved, a slide and the same slide with more points.
    let merged = talk::merge_same(&all, |a, b| {
        let share = talk::changed_share(&looks[a].thumb, &looks[b].thumb, THUMB_W, th);
        // A cut starts a shot, and every shot keeps a tile of its own.
        let (one, cut) = (all[a].from == all[b].from, scan.watch.cuts.contains(&all[b].from));
        (one || !cut) && talk::stands_for(looks[a].text(), looks[b].text(), share, one)
    });
    let mut slides: Vec<Slide> = merged.iter().map(|m| m.1.clone()).collect();
    let lines = |k: usize| &looks[merged[k].0].lines;
    let searched_s = (0.4 * dur).clamp(talk::OPENING_S, 180.0).min(dur);
    // The title is on the first screen with text of a title's size, if that screen is a
    // card. When it is a slide with its points or a window full of text, the video starts
    // somewhere inside the talk and no later heading is its title.
    let first = (0..slides.len()).take_while(|&k| secs(src, slides[k].frame) < searched_s).find(|&k| talk::prominent(lines(k), src.width, src.height));
    let midway = first.is_some_and(|k| !talk::title_card(lines(k), src.width, src.height));
    let mut title = first.filter(|_| !midway).map(|k| (slides[k].frame, lines(k).clone()));
    if first.is_none() {
        // Uncertain: nothing settled shows a title. Look at the opening twice a second.
        let have: Vec<u32> = slides.iter().map(|s| s.frame).collect();
        let found = dense_opening(src, scan, &have)?;
        for (f, _) in &found {
            let from = pictures.iter().rfind(|p| p.0 <= *f).map(|p| p.0).unwrap_or(0);
            slides.push(Slide { frame: *f, from, span: 0.5, keep: false, opening: true });
        }
        slides.sort_by_key(|s| s.frame);
        title = found.into_iter().next().filter(|(_, l)| talk::title_card(&l.lines, src.width, src.height)).map(|(f, l)| (f, l.lines));
    }
    if let Some(s) = title.as_ref().and_then(|(f, _)| slides.iter_mut().find(|s| s.frame == *f)) {
        s.keep = true;
    }
    // Tiles large enough for the small text, when a wider tile is enough for it.
    let mut heights: Vec<u32> = (0..merged.len()).filter(|&k| lines(k).len() >= 2).filter_map(|k| talk::small_text(lines(k))).collect();
    heights.sort_unstable();
    let typical = (!heights.is_empty()).then(|| heights[heights.len() / 2]);
    let scale = |cols: usize| slide_grid(src, cols).1 as f64 / src.width.max(1) as f64;
    let cols = match typical {
        Some(px) if (px as f64) * scale(4) < MIN_TEXT_PX && (px as f64) * scale(3) >= 0.85 * MIN_TEXT_PX => 3,
        _ => 4,
    };
    // Reserve space for a readable title before choosing the grid width.
    let pages = (scan.watch.cuts.len() + 1).div_ceil(MAX_SHEET_TILES).min(MAX_SHEETS);
    let (parity, widest) = overview_budget(src, cost, 0, pages);
    let zoom =
        title.as_ref().filter(|_| cost != Profile::Fixed).and_then(|(f, lines)| title_zoom(src, cost, *f, lines, widest as f64 / src.width.max(1) as f64));
    let tile_w = zoom.as_ref().map_or(widest, |z| overview_budget(src, cost, z.tokens, pages).1);
    // A crop must not turn the overview into unreadable thumbnails.
    let (zoom, tile_w) = if 2 * tile_w < widest { (None, widest) } else { (zoom, tile_w) };
    // Preserve the large title crop and every sample. For a single page
    // the grid is a time index, with fine print available via inspect.
    let tile_w = if cost == Profile::Pixel && pages == 1 { tile_w.min(INDEX_TILE_WIDTH) } else { tile_w };
    let overview = tile_w as f64 / src.width.max(1) as f64;
    let small = typical.filter(|px| (*px as f64) * overview < MIN_TEXT_PX).map(|px| (px, px as f64 * overview));
    Ok(Talk { slides, pictures, steps: scan.watch.steps.len(), cols, parity, pages, tile_w, title: title.map(|t| t.0), midway, zoom, small, searched_s })
}

/// Keep all the samples at the same scale. Use the widest grid among
/// layouts with the fewest empty cells and at most four rows.
fn overview_columns(n: usize) -> usize {
    (1..=4).rev().filter(|&cols| n.div_ceil(cols) <= 4).min_by_key(|&cols| n.div_ceil(cols) * cols).unwrap_or(4)
}

#[test]
fn compact_overviews_keep_all_tiles_without_an_almost_empty_row() {
    assert_eq!(overview_columns(9), 3);
    assert_eq!(overview_columns(6), 3);
    assert_eq!(overview_columns(16), 4);
}

impl Talk {
    /// `slides` laid out on as few sheets of `per` tiles as hold them: rows are shared out
    /// evenly over the sheets so that none ends up with a single tile.
    fn layout(&self, src: &VideoSource, cost: Profile, slides: &[Slide], cols: usize, per: usize, tile_w: Option<u32>) -> Vec<Img> {
        let pages = slides.len().div_ceil(per).max(1);
        let rows = slides.len().div_ceil(cols);
        let mut out = vec![];
        let mut at = 0;
        for p in 0..pages {
            let n = ((rows / pages + (p < rows % pages) as usize) * cols).min(slides.len() - at);
            if n == 0 {
                break;
            }
            let tiles = slides[at..at + n].iter().map(|s| Tile { frame: s.frame, t: secs(src, s.frame), tag: None }).collect();
            out.push(grid_img_at(src, cost, tiles, "slides", cols, tile_w));
            at += n;
        }
        out
    }

    /// The sheets. The first is the overview: the sixteen pictures (or fewer) that stood
    /// longest, over the whole talk, at what one FFmpeg scene sheet costs or less; with a
    /// smaller budget, fewer rows. The others hold the pictures that are not on it, in time
    /// order, up to three sheets within three quarters of the budget; the rest of the budget
    /// is for the manifest (a talk's shot list is long) and for images of events.
    fn sheets(&self, src: &VideoSource, cost: Profile, lim: &Limits) -> Vec<Img> {
        if self.slides.is_empty() {
            return vec![];
        }
        let zoom = self.zoom.as_ref().map(|z| z.tokens + lim.overhead).unwrap_or(0);
        let first = |rows: usize| {
            let overview = talk::overview(&self.slides, 4 * rows);
            let cols = if cost == Profile::Pixel && self.pages == 1 { overview_columns(overview.len()) } else { 4 };
            self.layout(src, cost, &overview, cols, 16, Some(self.tile_w))
        };
        let mut out =
            (1..=4).rev().map(first).find(|p| p[0].tokens <= self.parity && p[0].tokens + lim.overhead + zoom <= lim.tokens).unwrap_or_else(|| first(1));
        let shown: Vec<u32> = match &out[0].pic {
            Pic::Grid(tiles, ..) => tiles.iter().map(|t| t.frame).collect(),
            _ => vec![],
        };
        let rest: Vec<Slide> = self.slides.iter().filter(|s| !shown.contains(&s.frame)).cloned().collect();
        let (per, _) = slide_grid(src, self.cols);
        let most = rest.len().div_ceil(per).min(MAX_SHEETS - 1).min(lim.max_sheets.saturating_sub(1));
        let room = (lim.tokens / 4 * 3).saturating_sub(out[0].tokens + lim.overhead + zoom);
        let more = (1..=most)
            .rev()
            .map(|k| self.layout(src, cost, &talk::select(&rest, k * per), self.cols, per, None))
            .find(|p| p.iter().map(|i| i.tokens + lim.overhead).sum::<u32>() <= room);
        out.extend(more.unwrap_or_default());
        out
    }
}

/// Contact sheets of the shots: one tile per shot, more for long shots, in time order.
fn shot_sheets(src: &VideoSource, scan: &Scan, cost: Profile, shots: &[(u32, u32, u32)]) -> (Vec<Img>, Option<String>) {
    let cap = MAX_SHEETS * MAX_SHEET_TILES;
    let mut note = None;
    // Shots to show: all of them, or an even selection when there are more than tiles.
    let shown: Vec<usize> = if shots.len() <= cap {
        (0..shots.len()).collect()
    } else {
        note = Some(format!("{} shots; the contact sheets show {cap} of them, evenly chosen. `retina sheet --window` shows any range in full.", shots.len()));
        (0..cap).map(|k| k * shots.len() / cap).collect()
    };
    // A long shot gets a tile every `step` seconds; the step grows until everything fits.
    let mut step = 4.0;
    let tiles = loop {
        let mut tiles = vec![];
        for &k in &shown {
            let (s, e, rep) = shots[k];
            let len = end_secs(src, e) - secs(src, s);
            let extra = if len > 1.5 * step { (len / step).round() as u32 } else { 1 };
            for j in 0..extra.max(1) {
                let f = if extra <= 1 { rep } else { sharpest(src, scan, s + ((e - s) as f64 * (j as f64 + 0.5) / extra as f64) as u32, s, e) };
                tiles.push(Tile { frame: f, t: secs(src, f), tag: Some(format!("#{}", k + 1)) });
            }
        }
        if tiles.len() <= cap {
            break tiles;
        }
        step *= 1.5;
    };
    (paginate(tiles).into_iter().map(|c| grid_img(src, cost, c, "shots")).collect(), note)
}

/// Tiles split evenly over as few sheets as hold them: 13 tiles are one sheet, not 12 and 1.
fn paginate(tiles: Vec<Tile>) -> Vec<Vec<Tile>> {
    let pages = tiles.len().div_ceil(MAX_SHEET_TILES).max(1);
    let per = tiles.len().div_ceil(pages).max(1);
    tiles.chunks(per).map(|c| c.to_vec()).collect()
}

/// One contact sheet of evenly spaced moments. A tile that would repeat the frame of the tile
/// before it is left out, so a video that stops changing early does not fill the sheet with
/// copies of its last picture.
fn timeline_sheet(src: &VideoSource, scan: &Scan, cost: Profile) -> Img {
    let (n, dur) = (scan.frames, duration(src));
    let count = ((dur / 0.5).ceil() as usize).clamp(2, SHEET_TILES).min(n as usize);
    let spacing = dur / count as f64;
    let mut tiles: Vec<Tile> = vec![];
    for k in 0..count {
        // Even in time, not in frame index: a recording with a variable frame rate has most
        // of its frames where most happens. The sharpest frame nearby, within a third of the
        // spacing, so that neighbouring tiles cannot pick the same key frame.
        let f = frame_at(src, dur * (k as f64 + 0.5) / count as f64).min(n - 1);
        let reach = ((spacing / 3.0).min(0.25) * src.fps) as u32;
        let f = sharpest_within(scan, f, reach, 0, n - 1);
        if let Some(last) = tiles.last() {
            let still = (last.frame + 1..=f)
                .all(|g| scan.active_frac.get(g as usize).is_none_or(|a| *a == 0.0) && scan.delta.get(g as usize).is_none_or(|d| *d < 0.05));
            if f <= last.frame || still {
                continue;
            }
        }
        tiles.push(Tile { frame: f, t: secs(src, f), tag: None });
    }
    grid_img(src, cost, tiles, "timeline")
}

/// Text that streams in: many small regions change, well over the handful a dialog or a badge
/// makes. A terminal that prints an answer makes from dozens to hundreds per second.
fn streaming(scan: &Scan, dur: f64) -> bool {
    scan.regions.len() as f64 >= 20.0 * dur.max(1.0)
}

/// The frames a transcript is read from: every steady state, and one frame per half second of
/// any burst of changes longer than that.
fn transcript_points(src: &VideoSource, scan: &Scan) -> Vec<u32> {
    let states = &scan.watch.states;
    let n = scan.frames;
    let step = (0.5 * src.fps).round().max(1.0) as u32;
    let mut out: Vec<u32> = vec![];
    for (k, &s) in states.iter().enumerate() {
        out.push(s);
        let next = states.get(k + 1).copied().unwrap_or(n);
        let mut f = s + step;
        while f + step / 2 < next {
            // Only while something is still changing.
            if (f - step..=f).any(|g| scan.active_frac.get(g as usize).is_some_and(|a| *a > 0.0)) {
                out.push(f);
            }
            f += step;
        }
    }
    // The last picture, if the video ends while the screen is still changing.
    if out.last().is_some_and(|&l| l + step / 2 < n.saturating_sub(1)) && !states.contains(&(n - 1)) {
        out.push(n - 1);
    }
    out
}

/// One tile per steady state, for a screen recording with too many changes for a transcript.
fn state_sheets(src: &VideoSource, cost: Profile, states: &[u32]) -> (Vec<Img>, Option<String>) {
    let cap = MAX_SHEETS * MAX_SHEET_TILES;
    let shown: Vec<u32> = if states.len() <= cap { states.to_vec() } else { (0..cap).map(|k| states[k * (states.len() - 1) / (cap - 1)]).collect() };
    let note = (states.len() > cap)
        .then(|| format!("{} steady states; the sheets show {cap} of them, evenly chosen. `retina sheet --window` shows any range.", states.len()));
    let tiles: Vec<Tile> = shown.iter().map(|&f| Tile { frame: f, t: secs(src, f), tag: None }).collect();
    // When even four sheets cannot hold the states, let the first span the
    // recording, including the final screen. Keep the other samples in time order.
    if states.len() > cap {
        let mut overview = Vec::new();
        let mut rest = Vec::new();
        for (k, tile) in tiles.into_iter().enumerate() {
            if k == overview.len() * (cap - 1) / (MAX_SHEET_TILES - 1) {
                overview.push(tile);
            } else {
                rest.push(tile);
            }
        }
        let (_, tw) = overview_budget(src, cost, 0, 1);
        let tw = if cost == Profile::Pixel { tw.min(INDEX_TILE_WIDTH) } else { tw };
        let mut pages = vec![grid_img_at(src, cost, overview, "states", 4, Some(tw))];
        pages.extend(paginate(rest).into_iter().map(|c| grid_img(src, cost, c, "states")));
        return (pages, note);
    }
    (paginate(tiles).into_iter().map(|c| grid_img(src, cost, c, "states")).collect(), note)
}

/// Index of the frame shown at `t` seconds after the first frame.
pub fn frame_at(src: &VideoSource, t: f64) -> u32 {
    let target = src.pts[0] + t;
    src.pts.partition_point(|&p| p <= target + 1e-6).saturating_sub(1) as u32
}

/// One event per transcript sheet: the stretch of time whose text it holds, from the first
/// change to the moment the next sheet's text began (the last one stays to the end).
fn state_cands(src: &VideoSource, scan: &Scan, transcripts: &[sheet::Transcript]) -> Vec<Cand> {
    let last = scan.frames.saturating_sub(1);
    let mut out = vec![];
    let starts: Vec<u32> = transcripts.iter().map(|t| t.blocks.iter().map(|b| b.frame).min().unwrap_or(0)).collect();
    for (k, t) in transcripts.iter().enumerate() {
        if t.blocks.is_empty() {
            continue;
        }
        let first = starts[k];
        // The changes that led to the first block began after the previous sheet's last one.
        let since = if k == 0 { 0 } else { transcripts[k - 1].blocks.iter().map(|b| b.frame).max().unwrap_or(0) + 1 };
        let start = (since..=first).find(|&f| scan.active_frac.get(f as usize).is_some_and(|a| *a > 0.0)).unwrap_or(first);
        let end = starts.get(k + 1).map(|&n| n.saturating_sub(1)).unwrap_or(last).max(first);
        let (y0, y1) = (t.blocks.iter().map(|b| b.y0).min().unwrap_or(0), t.blocks.iter().map(|b| b.y1).max().unwrap_or(src.height));
        let rows = Rect::new(0, y0 as i32, src.width as i32, y1 as i32);
        out.push(Cand {
            f_start: start,
            f_end: end,
            frame: first,
            bbox: rows,
            kind: "screen",
            score: 0.0,
            persistent: k + 1 == transcripts.len(),
            count: t.blocks.len() as u32,
            color: None,
            global: false,
            sheet: Some(k),
            onset: false,
        });
    }
    out
}

/// Readable excerpts for a handful of changing, text-heavy screens. Keep
/// complete states in the grid. The strips are partial evidence only.
fn changed_text(src: &VideoSource, states: &[u32], cands: &[Cand]) -> Result<Option<sheet::Transcript>> {
    let mut frames = states.to_vec();
    // Keep the highest ranked persistent edit well away from the
    // samples already in the grid.
    if let Some(c) = cands.iter().find(|c| c.persistent && !c.global && states.iter().all(|&k| (secs(src, k) - secs(src, c.f_start)).abs() > 2.0)) {
        frames.push(c.f_start);
    }
    frames.sort_unstable();
    let views = look(src, &frames)?;
    if views.iter().filter(|v| v.lines.len() >= 8).count() * 2 < views.len() {
        return Ok(None);
    }
    let mut previous: Option<(&Look, Vec<u8>)> = None;
    let width = if src.width >= 1920 { (src.width as usize / 2).min(1152) } else { 1024 };
    let mut image = Rgb::new(width + 64, 0);
    let mut blocks = vec![];
    for (frame, v) in frames.into_iter().zip(&views) {
        if let Some((last, _)) = &previous {
            if v.lines.len() < last.lines.len() + 3 && talk::changed_share(&last.thumb, &v.thumb, THUMB_W, thumb_h(src)) < 0.035 {
                continue;
            }
        }
        let img = video::fetch_frames(src, &[frame])?.remove(0);
        let y = img.luma();
        let mut bands: Vec<(u32, u32)> = vec![];
        for line in &v.lines {
            if let Some((_, old)) = &previous {
                let start = line.y0 as usize * img.w;
                let end = line.y1 as usize * img.w;
                if y[start..end].iter().zip(&old[start..end]).filter(|(a, b)| a.abs_diff(**b) > 32).count() < (end - start) / 200 {
                    continue;
                }
            }
            let top = line.y0.saturating_sub(line.height().clamp(8, 18));
            let bottom = (line.y1 + 7).min(src.height);
            if let Some(b) = bands.last_mut().filter(|b| b.1 + 8 >= top) {
                b.1 = b.1.max(bottom);
            } else {
                bands.push((top, bottom))
            }
        }
        for (y0, y1) in bands {
            let h = ((y1 - y0) as usize * width).div_ceil(img.w);
            if image.h + h.max(16) + 3 > sheet::MAX_EDGE as usize || blocks.len() >= 64 {
                return Ok(None);
            }
            let strip = img.crop(&Rect::new(0, y0 as i32, img.w as i32, y1 as i32)).resize(width, h);
            let t = secs(src, frame);
            let start = image.h;
            image.h += h.max(16) + 3;
            image.data.resize(image.w * image.h * 3, 28);
            for (i, row) in strip.data.chunks(width * 3).enumerate() {
                let offset = ((i + start) * image.w + 64) * 3;
                image.data[offset..offset + row.len()].copy_from_slice(row);
            }
            crate::gen::text(&mut image, 4, start as i32 + 2, 9.0, [150, 190, 255], &sheet::stamp(t));
            blocks.push(sheet::Block { frame, t, y0, y1, full: false });
        }
        previous = Some((v, y));
    }
    Ok((blocks.first().map(|b| b.frame) != blocks.last().map(|b| b.frame)).then_some(sheet::Transcript { image, blocks }))
}

fn prepare(src: &VideoSource, scan: &Scan, tracked: Option<&TrackerOutput>, o: &AnalyzeOpts, content: Content, mut notes: Vec<String>) -> Result<Prep> {
    let still = scan.delta.iter().sum::<f32>() < 0.25 && scan.regions.is_empty();
    let shots = shots(src, scan);
    let dur = duration(src);
    let mut sheets = vec![];
    let mut transcripts = vec![];
    let cut_heavy = shots.len() >= 4 && shots.len() as f64 >= dur / 20.0;
    let states = &scan.watch.states;
    // A presentation: its settled pictures and its shots together, laid out in `choose`.
    let talk = if content == Content::Talk && !still && scan.frames > 0 { Some(talk_plan(src, scan, o.cost)?) } else { None };
    if still || talk.is_some() {
        // No sheet here: one keyframe, or the slides.
    } else if content != Content::Gameplay && states.len() >= 2 && streaming(scan, dur) {
        // Text that streams and scrolls (a terminal, a chat, a log): a transcript rebuilt
        // from the steady states and a sample every half second of a burst, so that text
        // which scrolled away before the picture settled is on it too.
        let st: Vec<(u32, f64)> = transcript_points(src, scan).into_iter().map(|f| (f, secs(src, f))).collect();
        let t = sheet::transcript(src, &st, TRANSCRIPT_H)?;
        // A screen that keeps being replaced instead of scrolling is not a transcript.
        let screens = t.iter().flat_map(|t| &t.blocks).filter(|b| b.full).count();
        if t.len() <= MAX_TRANSCRIPT_SHEETS && screens <= (states.len() / 2).max(2) {
            transcripts = t;
            // Leave at least two thirds of the source's linear resolution
            // for text. Keep tighter sheets and single pages as they are.
            if o.cost == Profile::Pixel && transcripts.len() > 1 && src.width <= 1680 {
                for t in &mut transcripts {
                    if t.image.w > 1184 {
                        t.image = t.image.resize(1184, (t.image.h * 1184).div_ceil(t.image.w));
                    }
                }
            }
            for (k, t) in transcripts.iter().enumerate() {
                let (w, h) = (t.image.w as u32, t.image.h as u32);
                sheets.push(Img {
                    pic: Pic::Transcript(k),
                    frame: t.blocks.first().map(|b| b.frame).unwrap_or(0),
                    w,
                    h,
                    tokens: o.cost.deliver(w, h).2,
                    event: None,
                    kind: "transcript",
                });
            }
        } else {
            let (s, note) = state_sheets(src, o.cost, states);
            sheets = s;
            notes.extend(note);
        }
    } else if cut_heavy && content != Content::Ui {
        let (s, note) = shot_sheets(src, scan, o.cost, &shots);
        sheets = s;
        notes.extend(note);
    } else if content != Content::Gameplay && states.len() >= 3 {
        // A screen recording: one tile per screen it settled on.
        let (s, note) = state_sheets(src, o.cost, states);
        sheets = s;
        notes.extend(note);
    } else if cut_heavy {
        let (s, note) = shot_sheets(src, scan, o.cost, &shots);
        sheets = s;
        notes.extend(note);
    }
    if sheets.is_empty() && !still && talk.is_none() {
        sheets.push(timeline_sheet(src, scan, o.cost));
    }
    let (units, unit): (Vec<(u32, u32)>, &'static str) = match (&talk, sheets.first().map(|s| s.kind)) {
        (Some(t), _) => (t.pictures.clone(), "pictures"),
        (None, Some("shots")) => (shots.iter().map(|s| (s.0, s.1)).collect(), "shots"),
        (None, Some("states")) => {
            (states.iter().enumerate().map(|(k, &f)| (f, states.get(k + 1).map(|n| n - 1).unwrap_or(scan.frames.saturating_sub(1)).max(f))).collect(), "states")
        }
        _ => (vec![], ""),
    };
    let transcript_mode = !transcripts.is_empty();

    let mut all = fast_cands(src, scan);
    let uncounted = all.len().saturating_sub(TOP);
    all.truncate(TOP);
    resolve_persistence(src, scan, &mut all);
    let fast = merge_simultaneous(merge_recurring(all));
    let (mut cands, uncounted) = match (tracked, o.motion) {
        // The motion estimator sees objects; the scanner sees what flashed for a few frames
        // (an error line, a debug overlay), which must not be lost by asking for --motion.
        (Some(res), true) => (interleave(motion_cands(src, res), fast.into_iter().filter(|c| c.kind == "flash").collect()), 0),
        (Some(res), false) => (interleave(motion_cands(src, res), fast), uncounted),
        _ => (fast, uncounted),
    };
    if !scan.onsets.is_empty() {
        let mut on = onset_cands(src, scan);
        on.truncate(TOP);
        let on = merge_simultaneous(merge_recurring(on));
        // The detector that suits the footage leads and the others fill the remaining places:
        // on a still screen the background differencer (what the selector was built for); on
        // camera or game footage, where nearly every region changes, appearances. Their
        // scores are on different scales, so ranks are compared, not scores.
        // Asked for --motion: the motion estimator keeps the lead.
        let (lead, fill) = if content.screen() || o.motion { (cands, on) } else { (on, cands) };
        cands = if o.tuning.onsets_first && !o.motion {
            let mut all = lead;
            for c in fill {
                if !all.iter().any(|o| same_shown(o, &c)) {
                    all.push(c);
                }
            }
            let n = all.len() as f64;
            all.iter_mut().enumerate().for_each(|(k, c)| c.score = (100.0 * (n - k as f64) / n).round());
            all
        } else {
            interleave_by(lead, fill, same_shown)
        };
    }
    if transcript_mode {
        // What streamed in is on the transcript: each block is an event that points at its
        // sheet, and only what came and went besides is listed on its own.
        // Glyphs that came and went while text streamed are on the transcript; a banner or a
        // toast is larger than a few characters.
        cands.retain(|c| c.kind == "flash" && c.bbox.w() >= 200 && c.bbox.h() >= 40);
    }
    // A cut changes every region at once: what starts on a cut frame is the cut, and the cut
    // is in `shots`.
    let cuts = &scan.watch.cuts;
    cands.retain(|c| c.global || c.sheet.is_some() || !cuts.iter().any(|&k| c.f_start.abs_diff(k) <= 1));
    add_color_events(src, scan, content, &mut cands);
    if transcript_mode {
        cands.extend(state_cands(src, scan, &transcripts));
    }
    // Picture-wide runs that are close together are one event; cuts are in the shot list.
    if shots.is_empty() {
        let gap = (0.5 * src.fps) as u32;
        let mut runs: Vec<(u32, u32)> = vec![];
        for g in &scan.globals {
            match runs.last_mut() {
                Some(l) if g.f_start <= l.1 + gap => l.1 = g.f_end,
                _ => runs.push((g.f_start, g.f_end)),
            }
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.1 - r.0));
        runs.truncate(MAX_GLOBAL_EVENTS);
        let full = Rect::new(0, 0, src.width as i32, src.height as i32);
        for (s, e) in runs {
            let kind = if e - s < gap.max(1) { "scene_change" } else { "global_motion" };
            cands.push(Cand {
                f_start: s,
                f_end: e,
                frame: e,
                bbox: full,
                kind,
                score: 0.0,
                persistent: false,
                count: 1,
                color: None,
                global: true,
                sheet: None,
                onset: false,
            });
        }
    }
    if content == Content::Ui
        && o.cost == Profile::Pixel
        && o.budget.is_none()
        && sheets.len() == 1
        && sheets[0].kind == "states"
        && (4..=16).contains(&states.len())
        && cuts.is_empty()
        && scan.watch.steps.len() >= 2
        && src.width >= 1024
    {
        if let Some(t) = changed_text(src, states, &cands)? {
            let tiles = states.iter().map(|&frame| Tile { frame, t: secs(src, frame), tag: None }).collect();
            sheets[0] = grid_img_at(src, o.cost, tiles, "states", 4, Some(144));
            let (w, h) = (t.image.w as u32, t.image.h as u32);
            sheets.push(Img { pic: Pic::Transcript(0), frame: t.blocks[0].frame, w, h, tokens: o.cost.deliver(w, h).2, event: None, kind: "text" });
            transcripts.push(t);
        }
    }
    Ok(Prep {
        end: dur,
        cands,
        uncounted,
        shots,
        sheets,
        transcripts,
        final_state: (content == Content::Ui).then_some(scan.frames.saturating_sub(1)),
        tail_changed: tail_changed(&scan.watch),
        stutters: scan.repeats.iter().map(|r| (r.f_start, r.frames)).collect(),
        repeat_details: None,
        repeat_events: None,
        discontinuities: vec![],
        content,
        notes,
        talk,
        units,
        unit,
        sampled: None,
        full_budget: None,
    })
}

// ---- plan ----

/// The image for a candidate: a crop, a crop with its before and after, or a whole frame.
fn picture(src: &VideoSource, cost: Profile, content: Content, c: &Cand, event: usize) -> Img {
    let (w, h) = (src.width, src.height);
    let last = src.frames().saturating_sub(1) as u32;
    let sp = content.params();
    // Interface text needs its line to be read; a game object needs less.
    // Never a sliver: a few letters or a few pixels out of context cannot be read.
    let min = if content.screen() { (320, 120) } else { (160, 120) };
    let roi = fast::crop_rect(&c.bbox, sp.pad, min, w, h);
    if 2 * roi.area() > w as i64 * h as i64 {
        let s = (fast::CONTEXT_EDGE as f64 / w.max(h) as f64).min(1.0);
        let (ow, oh) = (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1));
        return Img { pic: Pic::Frame, frame: c.frame, w: ow, h: oh, tokens: cost.deliver(ow, oh).2, event: Some(event), kind: "keyframe" };
    }
    // What was there before, and after: one image answers "did it appear from nothing" and
    // "is it gone again".
    let mut frames: Vec<(u32, &'static str)> = vec![];
    let brief = matches!(c.kind, "flash" | "color_flash" | "sudden_change" | "pop_in");
    // Something that appeared: show it a quarter of a second later, still there (or not).
    let sudden = matches!(c.kind, "sudden_change" | "pop_in");
    if roi.w() <= 500 && (brief || c.persistent) {
        if c.f_start > 0 {
            frames.push((c.f_start - 1, "before"));
        }
        let at = c.frame.clamp(c.f_start, c.f_end.max(c.f_start));
        frames.push((at, if brief { "at" } else { "after" }));
        let later = (at + ((0.25 * src.fps) as u32).max(2)).min(last);
        if brief && !sudden && c.f_end < last {
            frames.push((c.f_end + 1, "after"));
        } else if sudden && later > at {
            frames.push((later, "after"));
        }
    }
    if frames.len() >= 2 {
        let (pw, ph) = sheet::panels_size(&roi, frames.len());
        if pw <= sheet::MAX_EDGE {
            return Img { pic: Pic::Panels(roi, frames), frame: c.frame, w: pw, h: ph, tokens: cost.deliver(pw, ph).2, event: Some(event), kind: "crop" };
        }
    }
    let (rw, rh) = (roi.w() as u32, roi.h() as u32);
    Img { pic: Pic::Crop(roi), frame: c.frame, w: rw, h: rh, tokens: cost.deliver(rw, rh).2, event: Some(event), kind: "crop" }
}

fn choose(src: &VideoSource, prep: &Prep, cost: Profile, lim: &Limits) -> Plan {
    let mut images: Vec<Img> = vec![];
    let mut spent = 0u32;
    let slides = prep.talk.as_ref().map(|t| t.sheets(src, cost, lim));
    let sheets: &[Img] = slides.as_deref().unwrap_or(&prep.sheets);
    // A title too small to read in its tile comes first of all.
    if let Some(z) = prep
        .talk
        .as_ref()
        .and_then(|t| t.zoom.as_ref())
        .filter(|z| z.tokens + lim.overhead + sheets.first().map_or(0, |s| s.tokens + lim.overhead) <= lim.tokens)
    {
        spent += z.tokens + lim.overhead;
        images.push(z.clone());
    }
    // The overview first: sheets, as many as fit.
    // A transcript or a sheet of states ends on the final picture, which matters most: when
    // not all sheets fit, the last one is bought first and the gap is in the middle.
    let mut order: Vec<usize> = (0..sheets.len()).collect();
    if !compact_states(sheets) && sheets.last().is_some_and(|s| matches!(s.kind, "transcript" | "states")) {
        order.rotate_right(1);
    }
    let mut chosen: Vec<usize> = vec![];
    for k in order.into_iter().take(lim.max_sheets) {
        let s = &sheets[k];
        if spent + s.tokens + lim.overhead > lim.tokens {
            break;
        }
        spent += s.tokens + lim.overhead;
        chosen.push(k);
    }
    chosen.sort_unstable();
    // Never no overview: when no sheet fits, one smaller sheet with fewer, narrower tiles.
    // From two minutes on it goes before the images of events (one picture cannot stand for
    // the video); in a shorter clip a crop of what happened comes first.
    let mut fallback = None;
    if chosen.is_empty() && prep.end >= REDUCED_FIRST_S {
        fallback = reduced_sheet(src, cost, sheets, lim.tokens.saturating_sub(spent + lim.overhead));
        spent += fallback.as_ref().map_or(0, |(img, _)| img.tokens + lim.overhead);
    }
    // Some recordings are delivered as partial transcript rows. Include a
    // small whole-screen reference unless the grid already shows this state.
    if let Some(frame) = prep.final_state.filter(|&f| !chosen.is_empty() && !chosen.iter().any(|&k| state_view(&sheets[k], f).is_some())) {
        let (w, h) = state_size(src.width, src.height, 390);
        let tokens = cost.deliver(w, h).2;
        if spent + tokens + lim.overhead <= lim.tokens {
            spent += tokens + lim.overhead;
            images.push(Img { pic: Pic::Frame, frame, w, h, tokens, event: None, kind: "state" });
        }
    }
    // Then events, best first.
    let mut picked: Vec<(usize, Img)> = vec![];
    for (k, c) in prep.cands.iter().enumerate() {
        if picked.len() >= lim.max_crops.min(MAX_CROPS) {
            break;
        }
        if c.global || c.sheet.is_some() {
            continue;
        }
        let img = picture(src, cost, prep.content, c, k);
        if spent + img.tokens + lim.overhead > lim.tokens {
            continue;
        }
        spent += img.tokens + lim.overhead;
        picked.push((k, img));
    }
    // Events to list: those with an image, the picture-wide ones, and the best of the rest.
    let mut keep = vec![false; prep.cands.len()];
    picked.iter().for_each(|(k, _)| keep[*k] = true);
    let mut rest = 0;
    let mut dropped = prep.uncounted;
    for (k, c) in prep.cands.iter().enumerate() {
        if keep[k] {
            continue;
        }
        if c.global || c.sheet.is_some() || rest < lim.extra {
            keep[k] = true;
            rest += !(c.global || c.sheet.is_some()) as usize;
        } else {
            dropped += 1;
        }
    }
    let mut order: Vec<usize> = (0..prep.cands.len()).filter(|&k| keep[k]).collect();
    order.sort_by_key(|&k| (prep.cands[k].f_start, prep.cands[k].bbox.y0, prep.cands[k].bbox.x0));
    let mut index = vec![usize::MAX; prep.cands.len()];
    order.iter().enumerate().for_each(|(n, &k)| index[k] = n);
    for (k, mut img) in picked {
        img.event = Some(index[k]);
        images.push(img);
    }
    images.sort_by_key(|i| i.frame);
    if chosen.is_empty() && fallback.is_none() {
        fallback = reduced_sheet(src, cost, sheets, lim.tokens.saturating_sub(spent + lim.overhead));
        spent += fallback.as_ref().map_or(0, |(img, _)| img.tokens + lim.overhead);
    }
    // Without a sheet the picture itself is the context: one whole frame, shrunk if need be.
    // A thumbnail of a few dozen tokens shows nothing; with crops to look at, none is better.
    let left = lim.tokens.saturating_sub(spent + lim.overhead);
    if chosen.is_empty() && fallback.is_none() && (images.is_empty() || left >= 64) {
        let (w, h) = (src.width, src.height);
        let mut s = (fast::CONTEXT_EDGE as f64 / w.max(h) as f64).min(1.0);
        if cost.deliver((w as f64 * s) as u32, (h as f64 * s) as u32).2 > left {
            s = cost.fit_scale(w, h, left.max(16)).unwrap_or(s).min(s);
        }
        let (ow, oh) = (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1));
        let f = prep.final_state.unwrap_or((src.frames() / 2) as u32);
        images.push(Img { pic: Pic::Frame, frame: f, w: ow, h: oh, tokens: cost.deliver(ow, oh).2, event: None, kind: "keyframe" });
        images.sort_by_key(|i| i.frame);
    }
    // Sheets go last in the list and first in the manifest.
    images.extend(chosen.iter().map(|&k| sheets[k].clone()));
    let reduced = fallback.map(|(img, all)| {
        let shown = if let Pic::Grid(t, ..) = &img.pic { t.len() } else { 0 };
        images.push(img);
        (shown, all)
    });
    Plan { events: order.iter().map(|&k| prep.cands[k].clone()).collect(), images, dropped, reduced }
}

/// From this length on, a reduced overview sheet is bought before the images of events.
const REDUCED_FIRST_S: f64 = 120.0;

/// Tile counts and widths tried for a sheet that stands in for sheets that do not fit: most
/// tiles first, at a width that keeps a face or a title legible (208 px), then narrower.
const REDUCED_TILES: [usize; 6] = [16, 12, 9, 8, 6, 4];
const REDUCED_WIDTHS: [&[u32]; 2] = [&[320, 256, 208], &[160]];

/// One sheet of the tiles of `sheets`, evenly chosen, that costs at most `room` tokens, and
/// how many tiles all of them have. `None` when the sheets are not grids or even four
/// 160-pixel tiles do not fit.
fn reduced_sheet(src: &VideoSource, cost: Profile, sheets: &[Img], room: u32) -> Option<(Img, usize)> {
    let mut all: Vec<Tile> = sheets.iter().filter_map(|s| if let Pic::Grid(t, ..) = &s.pic { Some(t.clone()) } else { None }).flatten().collect();
    if all.is_empty() || sheets.iter().any(|s| !matches!(s.pic, Pic::Grid(..))) {
        return None;
    }
    all.sort_by_key(|t| t.frame);
    all.dedup_by_key(|t| t.frame);
    let kind = sheets[0].kind;
    for widths in REDUCED_WIDTHS {
        for n in REDUCED_TILES.into_iter().filter(|&n| n <= all.len()).chain((all.len() < 4).then_some(all.len())) {
            let tiles: Vec<Tile> = (0..n).map(|k| all[(2 * k + 1) * all.len() / (2 * n)].clone()).collect();
            let cols = if n <= 4 {
                n
            } else if n == 9 || n == 6 {
                3
            } else {
                4
            };
            for &tw in widths {
                let img = grid_img_at(src, cost, tiles.clone(), kind, cols, Some(tw.min(src.width)));
                if img.tokens <= room {
                    return Some((img, all.len()));
                }
            }
        }
    }
    None
}

fn compact_states(sheets: &[Img]) -> bool {
    sheets.first().is_some_and(|i| i.kind == "states" && matches!(i.pic, Pic::Grid(_, _, Some(_))))
}

fn is_sheet(i: &Img) -> bool {
    matches!(i.pic, Pic::Grid(..) | Pic::Transcript(_))
}

fn names(src: &VideoSource, images: &[Img]) -> Vec<String> {
    let (mut n, mut s) = (0, 0);
    images
        .iter()
        .map(|i| {
            if is_sheet(i) {
                s += 1;
                format!("sheet_{s:02}_{}.png", i.kind)
            } else {
                n += 1;
                let t = (secs(src, i.frame) * 1000.0).round() as i64;
                match i.event {
                    Some(e) => format!("{:03}_{}_e{}_{t}ms.png", n - 1, i.kind, e + 1),
                    None => format!("{:03}_{}_{t}ms.png", n - 1, i.kind),
                }
            }
        })
        .collect()
}

/// The images to open first, at most four: the overview sheets (the first and the last when
/// there are more), then the best-ranked colour flashes, pop-ins and sudden changes, then
/// changes that stayed and the best-ranked flash.
fn read_first(plan: &Plan, names: &[String], parity: Option<u32>) -> Vec<String> {
    let sheets: Vec<usize> = (0..plan.images.len()).filter(|&k| is_sheet(&plan.images[k])).collect();
    // A talk: overview, optional title zoom and additional pages for cut-heavy
    // footage, then event crops within the remaining allowance.
    let cap = parity.filter(|_| !sheets.is_empty());
    let mut spent = 0;
    let mut out: Vec<String> = match (sheets.len(), cap) {
        (0, _) => vec![],
        (_, Some(cap)) => {
            spent = plan.images[sheets[0]].tokens;
            let zoom = (0..plan.images.len()).find(|&k| plan.images[k].kind == "title" && spent + plan.images[k].tokens <= cap);
            spent += zoom.map(|k| plan.images[k].tokens).unwrap_or(0);
            let mut first: Vec<_> = zoom.into_iter().chain([sheets[0]]).map(|k| names[k].clone()).collect();
            // A long sequence of cuts needs more than one page. Keep the
            // overview first, then add complete pages in order while they fit.
            for &k in &sheets[1..] {
                if first.len() >= 4 || spent + plan.images[k].tokens > cap {
                    break;
                }
                spent += plan.images[k].tokens;
                first.push(names[k].clone());
            }
            first
        }
        (1 | 2, _) => sheets.iter().map(|&k| names[k].clone()).collect(),
        (n, _) => vec![names[sheets[0]].clone(), names[sheets[n - 1]].clone()],
    };
    if let Some(k) = plan.images.iter().position(|i| i.kind == "state") {
        out.push(names[k].clone());
    }
    let mut striking: Vec<(f64, usize)> = plan
        .images
        .iter()
        .enumerate()
        .filter_map(|(k, i)| i.event.map(|e| (k, &plan.events[e])))
        .filter(|(_, e)| matches!(e.kind, "color_flash" | "pop_in" | "sudden_change"))
        .map(|(k, e)| (e.score, k))
        .collect();
    striking.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Then what changed for good (a status that switched) and the best-ranked flash.
    let mut rest: Vec<(f64, usize)> = plan
        .images
        .iter()
        .enumerate()
        .filter_map(|(k, i)| i.event.map(|e| (k, &plan.events[e])))
        .filter(|(_, e)| (e.persistent && e.kind == "change") || e.kind == "flash")
        .map(|(k, e)| (e.score + if e.persistent { 1000.0 } else { 0.0 }, k))
        .collect();
    rest.sort_by(|a, b| b.0.total_cmp(&a.0));
    let room = 4usize.saturating_sub(out.len()).max(if cap.is_some() { 0 } else { 1 });
    let picks: Vec<usize> = striking.into_iter().chain(rest).map(|(_, k)| k).fold(vec![], |mut v, k| {
        if !v.contains(&k) {
            v.push(k);
        }
        v
    });
    let picks: Vec<usize> = match cap {
        Some(cap) => picks
            .into_iter()
            .filter(|&k| {
                let fits = spent + plan.images[k].tokens <= cap;
                spent += if fits { plan.images[k].tokens } else { 0 };
                fits
            })
            .collect(),
        None => picks,
    };
    out.extend(picks.into_iter().take(room).map(|k| names[k].clone()));
    if out.is_empty() {
        out.extend(plan.images.first().map(|_| names[0].clone()));
    }
    out
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

struct Coverage {
    gaps: Vec<(usize, usize)>,
    pictured: usize,
    partial: usize,
}

fn coverage<'a>(units: &[(u32, u32)], images: impl Iterator<Item = &'a Img>) -> Coverage {
    let mut complete = Vec::new();
    let mut partial = Vec::new();
    for i in images {
        match &i.pic {
            Pic::Frame => complete.push(i.frame),
            Pic::Grid(tiles, ..) => complete.extend(tiles.iter().map(|t| t.frame)),
            Pic::Crop(_) => partial.push(i.frame),
            Pic::Panels(_, frames) => partial.extend(frames.iter().map(|p| p.0)),
            Pic::Transcript(_) => {}
        }
    }
    let count = |gaps: &[(usize, usize)]| gaps.iter().map(|g| g.1 + 1 - g.0).sum::<usize>();
    complete.sort_unstable();
    let gaps = talk::uncovered(units, &complete);
    let missing = count(&gaps);
    complete.extend(partial);
    complete.sort_unstable();
    let partial = missing - count(&talk::uncovered(units, &complete));
    Coverage { gaps, pictured: units.len() - missing, partial }
}

#[test]
fn crops_and_panels_do_not_close_gaps() {
    let units = [(0, 9), (10, 19), (20, 29), (30, 39)];
    let image = |frame, pic| Img { frame, pic, w: 100, h: 100, tokens: 14, event: None, kind: "crop" };
    let roi = Rect::new(0, 0, 100, 100);
    let images = [
        image(5, Pic::Frame),
        image(12, Pic::Crop(roi)),
        image(21, Pic::Panels(roi, vec![(20, "before"), (21, "after")])),
        image(35, Pic::Grid(vec![Tile { frame: 35, t: 3.5, tag: None }], 1, None)),
    ];
    let all = coverage(&units, images.iter());
    assert_eq!((all.pictured, all.partial, all.gaps), (2, 2, vec![(1, 2)]));
    let first = coverage(&units, images[..2].iter());
    assert_eq!((first.pictured, first.partial, first.gaps), (1, 1, vec![(1, 3)]));
}

fn gap_bounds(src: &VideoSource, prep: &Prep, g: (usize, usize)) -> (f64, f64) {
    let first = prep.units[g.0].0 as usize;
    let end = prep.units[g.1].1 as usize + 1;
    (fast::time_of(src, first), if end >= src.frames() { prep.end } else { fast::time_of(src, end) })
}

fn gap_list(src: &VideoSource, prep: &Prep, gaps: &[(usize, usize)], detailed: bool) -> Vec<Value> {
    gaps.iter()
        .map(|&g| {
            let (a, b) = gap_bounds(src, prep, g);
            let display = |t: f64| if detailed { t } else { (t * 1e6).round() / 1e6 };
            let mut gap = json!({"start_s":display(a),"end_s":display(b),prep.unit:g.1-g.0+1});
            if detailed {
                gap["frame_range"] = json!([prep.units[g.0].0, prep.units[g.1].1 + 1]);
            }
            gap
        })
        .collect()
}

/// Where the shot list goes when it is too long for the manifest.
const SHOTS_FILE: &str = "shots.json";
/// A shot list longer than this may leave the manifest for [`SHOTS_FILE`] (it never does when
/// the budget holds it). A sheet shows up to `MAX_SHEETS * MAX_SHEET_TILES` shots.
const SHOTS_INLINE: usize = MAX_SHEETS * MAX_SHEET_TILES;

fn shot_list(src: &VideoSource, prep: &Prep) -> Vec<Value> {
    let end = |f: u32| if f as usize + 1 >= src.frames() { (prep.end * 1000.0).round() / 1000.0 } else { end_secs(src, f) };
    prep.shots
        .iter()
        .enumerate()
        .map(|(k, &(s, e, rep))| json!({"id": k + 1, "start_s": secs(src, s), "end_s": end(e), "frame_range": [s, e + 1], "rep_t": secs(src, rep)}))
        .collect()
}

fn manifest(
    src: &VideoSource,
    meta: &Meta,
    o: &AnalyzeOpts,
    (asked, budget): (u32, u32),
    out_abs: &std::path::Path,
    prep: &Prep,
    plan: &Plan,
    selector: &str,
    audio: &Value,
    legend: bool,
    shots_inline: bool,
) -> Value {
    let names = names(src, &plan.images);
    let end_secs = |src: &VideoSource, f: u32| if f as usize + 1 >= src.frames() { (prep.end * 1000.0).round() / 1000.0 } else { end_secs(src, f) };
    let r2 = |t: f64| (t * 100.0).round() / 100.0;
    let evs: Vec<Value> = plan
        .events
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let mut v = json!({"id": format!("e{}", n + 1), "kind": e.kind, "start_s": secs(src, e.f_start), "end_s": end_secs(src, e.f_end), "frame_range": [e.f_start, e.f_end + 1]});
            if e.persistent {
                v["persistent"] = json!(true);
            }
            if e.count > 1 {
                v["count"] = json!(e.count);
            }
            if let Some(c) = e.color {
                v["color"] = json!(c);
            }
            let image = plan.images.iter().position(|i| i.event == Some(n));
            if !e.global {
                v["bbox_xywh"] = json!(xywh(&e.bbox));
                // An event without an image is listed for its time and place only.
                if image.is_some() {
                    v["where"] = json!(place(&e.bbox, src.width, src.height));
                    v["score"] = json!(e.score.round() as i64);
                }
            }
            if let Some(k) = image {
                v["image"] = json!(names[k]);
            } else if let Some(t) = e.sheet {
                if let Some(k) = plan.images.iter().position(|i| matches!(i.pic, Pic::Transcript(j) if j == t)) {
                    v["image"] = json!(names[k]);
                }
            }
            v
        })
        .collect();
    let mut sheets = vec![];
    let mut imgs = vec![];
    for (i, name) in plan.images.iter().zip(&names) {
        match &i.pic {
            Pic::Grid(tiles, cols, tile_w) => {
                let mut v = json!({"file": name, "kind": i.kind, "tiles_t_s": tiles.iter().map(|t| r2(t.t)).collect::<Vec<_>>(), "tiles_frames": tiles.iter().map(|t| t.frame).collect::<Vec<_>>(), "tokens": i.tokens});
                if let Some(talk) = prep.talk.as_ref().filter(|_| i.kind == "slides") {
                    // When the picture on each tile appeared: the slide change or the cut.
                    let from = |f: u32| talk.slides.iter().find(|s| s.frame == f).map(|s| s.from).unwrap_or(f);
                    v["tiles_from_s"] = json!(tiles.iter().map(|t| r2(secs(src, from(t.frame)))).collect::<Vec<_>>());
                    let tw = sheet::grid_size((src.width, src.height), tiles.len(), *cols, *tile_w).2;
                    if *cols != 4 {
                        v["columns"] = json!(cols);
                    }
                    v["tile_scale"] = json!(r2(tw as f64 / src.width.max(1) as f64));
                    v["part"] = json!(if sheets.is_empty() { "overview" } else { "more" });
                }
                if i.kind == "states" && compact_states(&prep.sheets) {
                    v["part"] = json!(if sheets.is_empty() { "overview" } else { "more" });
                }
                sheets.push(v);
            }
            Pic::Transcript(k) => {
                let blocks = &prep.transcripts[*k].blocks;
                let mut v = json!({"file": name, "kind": i.kind, "blocks_t_s": blocks.iter().map(|b| r2(b.t)).collect::<Vec<_>>(), "blocks_frames": blocks.iter().map(|b| b.frame).collect::<Vec<_>>(), "tokens": i.tokens});
                if i.kind == "text" {
                    v["blocks_rows"] = json!(blocks.iter().map(|b| [b.y0, b.y1]).collect::<Vec<_>>());
                }
                sheets.push(v);
            }
            pic => {
                let mut v = json!({"file": name, "kind": i.kind, "t_s": secs(src, i.frame), "frame": i.frame, "tokens": i.tokens});
                match pic {
                    Pic::Crop(r) => {
                        v["bbox_xywh"] = json!(xywh(r));
                        if i.w != r.w() as u32 {
                            v["scale"] = json!(r2(i.w as f64 / r.w().max(1) as f64));
                        }
                    }
                    Pic::Panels(r, frames) => {
                        v["bbox_xywh"] = json!(xywh(r));
                        v["panels_t_s"] = json!(frames.iter().map(|f| secs(src, f.0)).collect::<Vec<_>>());
                        v["panels_frames"] = json!(frames.iter().map(|f| f.0).collect::<Vec<_>>());
                    }
                    _ => v["size"] = json!([i.w, i.h]),
                }
                if i.kind == "title" {
                    v["contrast"] = json!("lift_if_dark");
                }
                if let Some(e) = i.event {
                    v["event"] = json!(format!("e{}", e + 1));
                }
                imgs.push(v);
            }
        }
    }
    let shots = shot_list(src, prep);
    let mut st = prep.stutters.clone();
    let repeated: u32 = st.iter().map(|s| s.1).sum();
    st.sort_by_key(|s| std::cmp::Reverse(s.1));
    let st_dropped = st.len().saturating_sub(MAX_STUTTERS);
    st.truncate(MAX_STUTTERS);
    st.sort_unstable();
    let stutters: Vec<Value> = st
        .iter()
        .map(|&(f, n)| json!({"t_s": secs(src, f), "frame": f, "frames": n, "dur_s": ((end_secs(src, f + n - 1) - secs(src, f)) * 1000.0).round() / 1000.0}))
        .collect();

    let count = |k: &str| plan.events.iter().filter(|e| e.kind == k).count();
    let mut parts = vec![];
    if !prep.shots.is_empty() {
        parts.push(plural(prep.shots.len(), "shot", "shots"));
    }
    if let Some(t) = prep.talk.as_ref().filter(|t| t.steps > 0) {
        parts.push(plural(t.steps, "slide change", "slide changes"));
    }
    for (k, one, many) in [
        ("color_flash", "colour flash", "colour flashes"),
        ("pop_in", "pop-in", "pop-ins"),
        ("flash", "flash", "flashes"),
        ("sudden_change", "sudden change", "sudden changes"),
        ("change", "change", "changes"),
        ("recurring", "recurring change", "recurring changes"),
        ("motion", "moving object", "moving objects"),
        ("scene_change", "scene change", "scene changes"),
        ("global_motion", "picture-wide motion run", "picture-wide motion runs"),
    ] {
        if count(k) > 0 {
            parts.push(plural(count(k), one, many));
        }
    }
    let confirmed = prep.discontinuities.iter().filter(|c| c.geometry_confirmed).count();
    if confirmed > 0 {
        parts.push(plural(confirmed, "localized visual discontinuity", "localized visual discontinuities"));
    }
    if prep.sheets.iter().any(|s| s.kind == "text") {
        parts.push("changed text rows".into());
    } else if !prep.transcripts.is_empty() {
        parts.push(format!("text on screen over {}", plural(prep.transcripts.len(), "transcript sheet", "transcript sheets")));
    }
    let mut summary = if let Some(sm) = &prep.sampled {
        format!(
            "Read at {} frames ({} key frames), about one every {:.1} s: the picture changed between {} of {} neighbouring pairs, in {:.1} s.",
            sm.frames,
            sm.frames - sm.fillers,
            sm.spacing_s,
            sm.changes,
            sm.frames.saturating_sub(1),
            prep.end
        )
    } else if parts.is_empty() {
        "No change detected.".to_string()
    } else {
        format!("{} in {:.1} s.", parts.join(", "), duration(src))
    };
    if !prep.stutters.is_empty() {
        summary += &format!(" {} of repeated frames ({} frames).", plural(prep.stutters.len(), "run", "runs"), repeated);
    }
    let mut notes = vec![];
    match plan.images.iter().find(|i| is_sheet(i)).map(|i| i.kind) {
        Some("slides") => {
            let more = plan.images.iter().filter(|i| i.kind == "slides").count() - 1;
            notes.push(format!(
                "Start with sheet 1, the overview: the pictures of the talk that stayed longest (slides, shots, steps of a demo), each once it had settled, with its time; `tiles_from_s` is when that picture appeared.{} Read a tile at full size with `retina inspect --frame <n>` (`tiles_frames`).",
                match more {
                    0 => String::new(),
                    1 => " Sheet 2 holds the pictures that are not on it, in time order: open it for a slide the overview does not show.".to_string(),
                    n => format!(" Sheets 2 to {} hold the pictures that are not on it, in time order: open them for a slide the overview does not show.", n + 1),
                }
            ));
        }
        Some("shots") => notes.push(format!(
            "Start with the sheets: one tile per shot (`#n`), in time order, each with its time. `{}` has the exact cut times.",
            if shots_inline { "shots" } else { SHOTS_FILE }
        )),
        Some("keyframes") => notes.push(format!(
            "Start with the sheets: moments read at key frames, in time order, each with its time. Only key frames were read (about one every {:.0} s): what lasts less than that can be missed, and a change is only known to lie between two of them. Zoom with `retina sheet <video> --window a..b`, read a frame with `retina inspect <video> --at <t>`, or run again with `--scan full` to read every frame (much slower).",
            prep.sampled.as_ref().map_or(0.0, |s| s.spacing_s)
        )),
        Some("transcript") => notes.push("Start with the sheets: they hold, in time order, what became new on screen (scrolling undone), at native size. Read them like a transcript; each block is a `screen` event.".to_string()),
        Some("states") if prep.sheets.iter().any(|s|s.kind=="text") => notes.push("The grid shows steady states. The text sheet samples changed rows, with source row ranges [start,end) in blocks_rows.".to_string()),
        Some("states") if compact_states(&prep.sheets) => notes.push("Sheet 1 samples steady states across the recording. Later sheets show additional states in time order.".to_string()),
        Some("states") => notes.push("Start with the sheets: one tile per steady state (the screen after it settled), in time order. Read one at full size with `retina inspect --at <t>`.".to_string()),
        Some(_) => notes.push("Start with the sheet: evenly spaced moments, each with its time.".to_string()),
        None => {}
    }
    if !plan.events.is_empty() {
        notes.push("Events are regions that changed, ranked by rarity, not by relevance. If none shows what you look for, say so or scan with `retina inspect --stats-only`; do not read an answer into them.".to_string());
    }
    notes.extend(prep.notes.iter().cloned());
    let full = coverage(&prep.units, plan.images.iter());
    let missing = prep.units.len() - full.pictured;
    let mut longest = full.gaps.clone();
    let span = |g| {
        let (a, b) = gap_bounds(src, prep, g);
        b - a
    };
    longest.sort_by(|a, b| span(*b).total_cmp(&span(*a)));
    longest.truncate(MAX_UNCOVERED);
    longest.sort_unstable();
    let uncovered = gap_list(src, prep, &longest, false);
    if missing > 0 {
        notes.push(format!("{missing} {} have no tile. Nothing is known about them. Check all gaps before claiming absence.", prep.unit));
    }
    if let Some(t) = &prep.talk {
        match (t.title, t.midway) {
            (Some(_), _) => notes.push("`title_window` marks a possible opening title card. Check the text before naming the talk.".to_string()),
            (None, true) => notes.push(
                "No `title_window`: the first heading looks like a content slide. The clip may start mid-talk. Check the opening before naming the talk.".to_string(),
            ),
            (None, false) => notes.push(format!(
                "No `title_window`: no likely title card was found in the first {:.0} s, also looked at twice a second over the first {:.0}. If a title or name is unclear, report unknown; do not infer one from a logo.",
                t.searched_s,
                talk::OPENING_S.min(duration(src))
            )),
        }
        if let Some((px, tile)) = t.small {
            notes.push(format!(
                "Small text (lower-case letters about {px} px tall in the video) is about {tile:.0} px in a tile, too small to read reliably: before quoting it or saying it is not there, read that tile's frame at full size with `retina inspect <video> --frame <n>`."
            ));
        }
    }
    let shown = plan.images.iter().filter(|i| is_sheet(i)).count();
    let larger = match prep.full_budget {
        Some(b) => format!("`--budget-tokens {b}` shows them all"),
        None => "a larger --budget-tokens shows more".to_string(),
    };
    if let Some((n, all)) = plan.reduced {
        notes.push(format!(
            "The budget holds no whole sheet: one smaller sheet shows {n} of the {all} tiles, evenly chosen. {larger}; `retina sheet <video> --window a..b` shows any range in full."
        ));
    } else if shown < prep.sheets.len() {
        notes.push(format!(
            "{shown} of {} sheets fit the budget (see their times for what is missing). {larger}; `retina sheet <video> --window a..b` shows any range in full.",
            prep.sheets.len()
        ));
    } else if prep.talk.is_some() && prep.full_budget.is_some() {
        notes.push(format!("Not every picture of the talk has a tile at this budget: {larger}."));
    }
    if !shots_inline && !prep.shots.is_empty() {
        notes.push(format!("The shot list ({} shots) is in {SHOTS_FILE}, left out of this manifest to fit the budget.", prep.shots.len()));
    }
    if plan.dropped > 0 {
        notes.push(format!("{} lower-ranked changes are not listed.", plan.dropped));
    }
    if st_dropped > 0 {
        notes.push(format!("{st_dropped} shorter stutters are not listed."));
    }
    if repeated as usize * 4 > src.frames() {
        notes.push("More than a quarter of the frames repeat the previous one: the content probably runs at a lower frame rate than the file.".to_string());
    }
    let image_tokens: u32 = plan.images.iter().map(|i| i.tokens).sum();
    let (n1, t1) = ffmpeg_1fps_tokens(src, o.cost);
    let mut m = json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "out_dir": out_abs.to_string_lossy(),
        "video": {"path": o.video.canonicalize().unwrap_or(o.video.clone()).to_string_lossy(), "duration_s": (prep.end*1000.0).round()/1000.0, "fps": (src.fps * 1000.0).round() / 1000.0, "width": src.width, "height": src.height, "frames": src.frames(), "codec": meta.codec},
        "selector": selector,
        "profile": prep.content.name(),
        "cost_model": o.cost.name(),
        "tokens": {"budget": asked, "budget_effective": budget, "estimated": 0, "images": image_tokens, "manifest": 0, "ffmpeg_1fps": t1, "ffmpeg_1fps_frames": n1},
        "summary": summary,
        "sheets": sheets,
        "events": evs,
        "images": imgs,
        "stutters": stutters,
        "stutter_totals": {"runs": prep.stutters.len(), "frames": repeated},
        "notes": notes,
        "units": "Files are in out_dir. Times are seconds from the first frame, rounded to the millisecond; frame_range is the same span in exact frame numbers, [first, end): pass it as `inspect --frames first..end` or `trim --start-frame first --end-frame end`. end_s is when the change ended; persistent: it was still there at the end of the video. bbox_xywh: x,y,width,height in source pixels, usable as --crop. panels_t_s, panels_frames: an image with several panels, left to right.",
    });
    if !legend {
        // The key to the fields is the first thing a tight budget gives up: it is the same
        // text in every manifest (`retina analyze --help`, docs/REFERENCE.md).
        m.as_object_mut().map(|o| o.remove("units"));
    }
    if shots_inline {
        m["shots"] = json!(shots);
    } else if !shots.is_empty() {
        m["shots_total"] = json!(shots.len());
        m["shots_file"] = json!(SHOTS_FILE);
    }
    for (confirmed, key, total_key) in
        [(true, "visual_discontinuities", "visual_discontinuities_total"), (false, "localized_transitions", "localized_transitions_total")]
    {
        let listed = if legend { 20 } else { 3 };
        let changes = prep.discontinuities.iter().filter(|c| c.geometry_confirmed == confirmed);
        let total = changes.clone().count();
        if total > 0 {
            m[key] = json!(changes
                .take(listed)
                .map(|c| json!({
                    "transition": if c.abrupt { "cut" } else { "blend" },
                    "start_s": secs(src, c.start),
                    "end_s": end_secs(src, c.end),
                    "frame_range": [c.start, c.end + 1]
                }))
                .collect::<Vec<_>>());
        }
        if total > listed {
            m[total_key] = json!(total);
        }
    }
    if !audio.is_null() {
        m["audio"] = audio.clone();
    }
    if let Some((t, f)) = prep.talk.as_ref().and_then(|t| t.title.map(|f| (t, f))) {
        let from = t.slides.iter().find(|s| s.frame == f).map(|s| s.from).unwrap_or(f);
        let until = t.pictures.iter().find(|p| p.0 == from).map(|p| p.1).unwrap_or(f);
        let mut v = json!({"uncertain":true,"start_s": secs(src, from), "end_s": end_secs(src, until), "t_s": secs(src, f), "frame": f});
        let tile = plan.images.iter().zip(&names).find_map(|(i, name)| match &i.pic {
            Pic::Grid(tiles, ..) => tiles.iter().position(|t| t.frame == f).map(|k| (name, k)),
            _ => None,
        });
        if let Some((name, k)) = tile {
            v["sheet"] = json!(name);
            v["tile"] = json!(k + 1);
        }
        if let Some((_, name)) = plan.images.iter().zip(&names).find(|(i, _)| i.kind == "title") {
            v["zoom"] = json!(name);
        }
        m["title_window"] = v;
    }
    let cap = prep.talk.as_ref().map(|t| t.parity * t.pages as u32).or_else(|| compact_states(&prep.sheets).then(|| overview_budget(src, o.cost, 0, 1).0));
    // A single-page overview and title already answer the first read.
    // Unrelated flashes, close-ups and additional sheets stay in the index.
    let cap = if o.cost == Profile::Pixel && (prep.talk.as_ref().is_some_and(|t| t.pages == 1) || compact_states(&prep.sheets)) {
        Some(
            plan.images.iter().find(|i| is_sheet(i)).map_or(0, |i| i.tokens)
                + plan.images.iter().filter(|i| matches!(i.kind, "title" | "text")).map(|i| i.tokens).sum::<u32>(),
        )
    } else {
        cap
    };
    let first = read_first(plan, &names, cap);
    if let Some(frame) = prep.final_state {
        let mut state = json!({"frame":frame,"zoom":"--final-state"});
        for (img, name) in plan.images.iter().zip(&names) {
            if let (Some(tile), Some(k)) = (state_view(img, frame), first.iter().position(|file| file == name)) {
                state["file_no"] = json!(k + 1);
                if tile > 0 {
                    state["tile"] = json!(tile);
                }
                break;
            }
        }
        if prep.tail_changed {
            state["warning"] = json!(TAIL_WARNING);
        }
        m["final_state"] = state;
    }
    if cap.is_some() {
        // What the recommended images cost together.
        m["tokens"]["read_first"] = json!(plan.images.iter().zip(&names).filter(|(_, n)| first.contains(n)).map(|(i, _)| i.tokens).sum::<u32>());
    }
    if !prep.units.is_empty() {
        let recommended = coverage(&prep.units, plan.images.iter().zip(&names).filter(|(_, n)| first.contains(n)).map(|(i, _)| i));
        let mut cov = json!({"unit":prep.unit,"total":prep.units.len(),"pictured":full.pictured,"partial_only":full.partial,
            "gaps_total":full.gaps.len(),"truncated":full.gaps.len()>uncovered.len(),
            "recommended":{"pictured":recommended.pictured,"partial_only":recommended.partial,"gaps_total":recommended.gaps.len()}});
        if !recommended.gaps.is_empty() {
            cov["file"] = json!("gaps.json");
        }
        m["coverage"] = cov;
        if missing > 0 {
            m["uncovered"] = json!(uncovered);
        }
    }
    m["read_first"] = json!(first);
    // The manifest is read by the model too, so its own text is part of the estimate. The
    // numbers written below add a few characters; 12 tokens cover them and `elapsed_ms`. The two
    // absolute paths count as 64 characters each, whatever they are: otherwise the directory
    // the command runs in would change the budget left for images, and so the result.
    let mut nominal = m.clone();
    nominal["out_dir"] = json!("p".repeat(64));
    nominal["video"]["path"] = json!("p".repeat(64));
    let mt = text_tokens(&nominal) + 12;
    m["tokens"]["manifest"] = json!(mt);
    m["tokens"]["estimated"] = json!(image_tokens + mt);
    m
}

/// Saturated letters on a dark slide may be almost as dim as the background
/// in grayscale. Lift the weaker channels toward the strongest in the reading
/// crop only. The overview and inspect retain the original colours.
fn lift_title_ink(img: &mut Rgb) {
    let bright = img.data.chunks_exact(3).filter(|p| p.iter().any(|&v| v >= 96)).count();
    if bright * 2 >= img.w * img.h {
        return;
    }
    for p in img.data.chunks_exact_mut(3) {
        let peak = p[0].max(p[1]).max(p[2]) as u16;
        for c in p {
            *c = ((3 * *c as u16 + 7 * peak) / 10) as u8;
        }
    }
}

#[test]
fn title_contrast_lifts_dim_coloured_letters_only_on_dark_cards() {
    let mut crop = Rgb::new(3, 1);
    crop.data.copy_from_slice(&[30, 30, 30, 30, 30, 30, 165, 32, 122]);
    let before = crop.luma();
    lift_title_ink(&mut crop);
    let after = crop.luma();
    assert_eq!(before[..2], after[..2]);
    assert!(after[2] > before[2] + 40);
    crop.data[..6].fill(245);
    let light = crop.data.clone();
    lift_title_ink(&mut crop);
    assert_eq!(crop.data, light);
}

fn render(src: &VideoSource, prep: &Prep, images: &[Img], paths: &[PathBuf], preview: Option<&std::path::Path>) -> Result<()> {
    // Whole frames and plain crops in one batch.
    let (mut reqs, mut out) = (vec![], vec![]);
    for (i, p) in images.iter().zip(paths) {
        let roi = match &i.pic {
            Pic::Frame => None,
            Pic::Crop(r) => Some(*r),
            _ => continue,
        };
        let req = ExportRequest { frame: i.frame, roi, out_w: i.w, out_h: i.h };
        if i.kind == "title" {
            let mut crop = CpuBackend.export(src, &[req])?.remove(0);
            lift_title_ink(&mut crop);
            crop.write_png(p)?;
            continue;
        }
        reqs.push(req);
        out.push(p.clone());
    }
    export(src, &reqs, &out)?;
    // Panels a few at a time: each fetches two or three frames.
    let composed: Vec<(&Img, &PathBuf)> =
        images.iter().zip(paths).filter(|(i, _)| matches!(i.pic, Pic::Panels(..) | Pic::Grid(..) | Pic::Transcript(_))).collect();
    for chunk in composed.chunks(4) {
        chunk.par_iter().try_for_each(|(i, p)| -> Result<()> {
            let img: Rgb = match &i.pic {
                Pic::Panels(roi, frames) => {
                    let f: Vec<(u32, f64, &str)> = frames.iter().map(|&(f, word)| (f, secs(src, f), word)).collect();
                    sheet::panels(src, *roi, &f)?
                }
                Pic::Grid(tiles, cols, tile_w) => sheet::grid(src, tiles, *cols, *tile_w, None)?,
                Pic::Transcript(k) => return prep.transcripts[*k].image.write_png(p),
                _ => unreachable!(),
            };
            if i.kind == "timeline" {
                if let Some(path) = preview {
                    let h = (img.h * PREVIEW_WIDTH).div_ceil(img.w);
                    img.resize(PREVIEW_WIDTH, h).write_png(path)?;
                }
            }
            img.write_png(p)
        })?;
    }
    Ok(())
}

/// The default budget grows with the video: 4,000 tokens, plus 60 per second, up to 12,000.
pub fn auto_budget(duration_s: f64) -> u32 {
    (4000.0 + 60.0 * duration_s).clamp(4000.0, 12000.0) as u32
}

/// What `analyze` spends when no budget is given: [`auto_budget`], held to the cost of one
/// frame per second (`blind`) when that is less, and never under the minimum budget.
pub fn default_budget(duration_s: f64, blind: u64) -> u32 {
    let auto = auto_budget(duration_s);
    if blind < auto as u64 {
        (blind as u32).max(MIN_BUDGET)
    } else {
        auto
    }
}

/// The audio section without its lists (their lengths stay), for a manifest that does not
/// fit its budget otherwise. `None`: there is nothing left to drop.
fn lean_audio(audio: &Value) -> Option<Value> {
    let mut a = audio.clone();
    let o = a.as_object_mut()?;
    let mut dropped = false;
    for k in ["silences", "active_segments", "peaks", "clipping_at_s"] {
        if let Some(n) = o.get(k).and_then(|v| v.as_array()).map(|v| v.len()).filter(|n| *n > 0) {
            let total = o.get(&format!("{k}_total")).and_then(|v| v.as_u64()).unwrap_or(n as u64);
            o.remove(k);
            if k != "clipping_at_s" {
                o.insert(format!("{k}_total"), json!(total));
            }
            dropped = true;
        }
    }
    if dropped {
        o.insert("lists".into(), json!("left out to fit the budget; `retina audio <video> --json` has them"));
    }
    dropped.then_some(a)
}

/// Fit images plus manifest text into `budget`. A plan is bought with an estimate of the text
/// each image brings; the manifest is then written and measured, and what does not fit is
/// dropped a little at a time: events without an image, then the key to the fields
/// (`units`), then crops, then the audio lists, then a long shot list (to a file), then
/// sheets; the last sheet shrinks to fewer, smaller tiles instead of going ([`reduced_sheet`]).
/// `None`: even the least does not fit.
#[allow(clippy::too_many_arguments)]
fn fit(
    src: &VideoSource,
    meta: &Meta,
    o: &AnalyzeOpts,
    (asked, budget): (u32, u32),
    out_abs: &std::path::Path,
    prep: &Prep,
    selector: &str,
    audio: &Value,
) -> Option<(Value, Plan)> {
    let mut lim = Limits { tokens: budget.saturating_sub(350), overhead: 75, max_crops: usize::MAX, max_sheets: usize::MAX, extra: MAX_UNPICTURED };
    let mut audio = std::borrow::Cow::Borrowed(audio);
    let mut legend = true;
    let mut shots_inline = true;
    for _ in 0..200 {
        let plan = choose(src, prep, o.cost, &lim);
        let m = manifest(src, meta, o, (asked, budget), out_abs, prep, &plan, selector, &audio, legend, shots_inline);
        let total = m["tokens"]["estimated"].as_u64().unwrap_or(0) as u32;
        if total <= budget {
            return Some((m, plan));
        }
        let over = total - budget;
        let unpictured =
            plan.events.iter().enumerate().filter(|(n, e)| !e.global && e.sheet.is_none() && !plan.images.iter().any(|i| i.event == Some(*n))).count();
        let crops = plan.images.iter().filter(|i| i.event.is_some()).count();
        let sheets = plan.images.iter().filter(|i| is_sheet(i)).count();
        // The whole frame that stands in for a missing sheet takes what is left: shrink it
        // before giving up an event's image.
        let filler = plan.images.iter().find(|i| i.event.is_none() && i.kind == "keyframe").map(|i| i.tokens).unwrap_or(0);
        // So does the smaller sheet of a short clip, bought with what the events left.
        let leftover = (sheets == 0 && filler > 0) || (plan.reduced.is_some() && prep.end < REDUCED_FIRST_S);
        if unpictured > 0 {
            lim.extra = unpictured - (over as usize).div_ceil(30).clamp(1, unpictured);
        } else if legend {
            // An image is worth more than the same explanation in every manifest.
            legend = false;
        } else if leftover && lim.tokens > over + 32 {
            // It grows back into whatever a dropped crop frees, so it must shrink first.
            lim.tokens -= over.max(16);
        } else if crops > 0 && prep.talk.is_some() {
            // Beside the sheets of a talk an image of an event is a whole frame as often as
            // a crop: counted at what these cost, so that no more go than must.
            let each = plan.images.iter().filter(|i| i.event.is_some()).map(|i| i.tokens + lim.overhead + 60).sum::<u32>() as usize / crops;
            lim.max_crops = crops - (over as usize).div_ceil(each.max(150)).clamp(1, crops);
        } else if crops > 0 {
            lim.max_crops = crops - (over as usize).div_ceil(150).clamp(1, crops);
        } else if let Some(lean) = lean_audio(&audio) {
            // Spans of silence and sound are a long list on speech or a metronome; their
            // counts stay, and `retina audio --json` lists them all. A sheet is worth more.
            audio = std::borrow::Cow::Owned(lean);
        } else if shots_inline && prep.shots.len() > SHOTS_INLINE {
            // Hundreds of shots (a long video) are thousands of tokens of text: they go to a
            // file before an overview sheet does.
            shots_inline = false;
        } else if sheets > 1 {
            lim.max_sheets = sheets - 1;
        } else if lim.tokens > over + 32 {
            lim.tokens -= over.max(16);
        } else {
            break;
        }
    }
    None
}

/// Everything `analyze` decides before it writes a file.
struct Built {
    src: VideoSource,
    prep: Prep,
    plan: Plan,
    manifest: Value,
    out_abs: PathBuf,
}

/// A still slide with a live inset can look like dozens of different
/// application states. Require sustained changes concentrated in one corner,
/// no cuts or slide steps, and text elsewhere on the stationary page.
fn inset_motion(peaks: &[Option<Rect>], width: u32, height: u32) -> bool {
    let mut corners = [0usize; 4];
    let mut count = 0;
    for r in peaks.iter().flatten() {
        count += 1;
        let (x, y) = (r.x0 + r.x1, r.y0 + r.y1);
        let edge = |v: i32, size: u32| v < size as i32 * 2 / 3 || v > size as i32 * 4 / 3;
        if edge(x, width) && edge(y, height) {
            corners[(x > width as i32) as usize + 2 * (y > height as i32) as usize] += 1;
        }
    }
    count >= 20 && corners.iter().any(|c| 10 * c >= 9 * count)
}

#[test]
fn panel_changes_must_stay_in_one_corner() {
    let peak = Some(Rect::new(85, 85, 95, 95));
    let mut frames = vec![peak; 100];
    assert!(inset_motion(&frames, 100, 100));
    frames[..30].fill(Some(Rect::new(1, 1, 9, 9)));
    assert!(!inset_motion(&frames, 100, 100));
    assert!(!inset_motion(&frames[..3], 100, 100));
}

/// Timing alone also describes games, lyric cards and paginated applications.
/// Look for a heading over smaller body lines on multiple settled pages when
/// cuts are missing, the camera keeps moving or pages switch from total stillness.
fn route(src: &VideoSource, scan: &Scan, end: f64) -> Result<Content> {
    let (global, active, motion) = Content::stats(scan);
    if global >= 0.10 || motion >= 1.0 {
        return Ok(Content::Gameplay);
    }
    let fallback = if global < 0.02 && motion < 0.5 { Content::Ui } else { Content::General };
    let time = |f: u32| if f >= scan.frames { end } else { fast::time_of(src, f as usize) };
    let w = &scan.watch;
    // A small live counter on otherwise static pages can raise the median
    // luma delta. Still require page layout evidence for such overlays.
    let static_pages = motion < 0.005 || (motion < 0.1 && active < 0.003 && inset_motion(&w.peak_bbox, src.width, src.height));
    if Content::presentation_at(scan, time) && !static_pages {
        return Ok(Content::Talk);
    }
    if w.steps.is_empty() && w.cuts.is_empty() {
        if end >= 30.0 && w.states.len() >= 8 && inset_motion(&w.peak_bbox, src.width, src.height) {
            let frames = [0, frame_at(src, end / 2.0), scan.frames - 1];
            let views = look(src, &frames)?;
            if views.iter().all(|v| v.lines.len() >= 3)
                && views.windows(2).all(|pair| talk::changed_share(&pair[0].thumb, &pair[1].thumb, THUMB_W, thumb_h(src)) < 0.15)
            {
                return Ok(Content::Talk);
            }
        }
        return Ok(fallback);
    }
    if end < 16.0 || !Content::held(scan, time) || (!static_pages && w.steps.len() as f64 * 8.0 > end) {
        return Ok(fallback);
    }
    let mut frames: Vec<_> = (0..5).map(|k| frame_at(src, end * (k as f64 + 0.5) / 5.0)).collect();
    frames.dedup();
    let looks = look(src, &frames)?;
    let pages = looks.iter().filter(|l| talk::deck_layout(&l.lines, src.height)).count();
    Ok(if pages >= 2 { Content::Talk } else { fallback })
}

/// Scan, prepare and fit the plan into the budget. `out_dir` is called once, when the
/// manifest needs the output directory's absolute path.
/// Read every frame: the scan, the route, the motion estimator when it is wanted, then the
/// prepared overview and events. Also the audio section, measured meanwhile.
fn full_prep(src: &mut VideoSource, o: &AnalyzeOpts) -> Result<(Prep, &'static str, Value)> {
    // The audio is decoded and measured while the video is scanned.
    let (w, h) = fast::scan_size(src);
    let mut continuity = crate::continuity::Detector::new(w, h);
    let (mut col, events) = match &o.repeat {
        Some(r) => {
            let (c, e) = r.collector(src, (0, src.frames()), "full")?;
            (Some(c), Some(e))
        }
        None => (None, None),
    };
    let (scan, audio) = rayon::join(
        || fast::scan_frames_tapped(src, &o.tuning, Some(&mut continuity), col.as_mut()),
        || crate::product::audio_section(&o.video, o.extract_wav.as_deref(), true),
    );
    let scan = scan?;
    let repeat_details = col.map(|c| c.finish(src.frames())).transpose()?;
    let audio = audio?;
    crate::util::phase("scan+audio");
    let mut notes: Vec<String> = reconcile(src, scan.frames as usize).into_iter().collect();
    let src = &*src;
    let end = fast::time_of(src, src.frames());
    let detected = if o.content.is_some() { Content::detect(&scan) } else { route(src, &scan, end)? };
    let content = o.content.unwrap_or(detected);
    crate::util::phase("route");
    let dur = duration(src);
    // The motion estimator is three to seven times slower than the scan. It runs when asked
    // for, and on its own for what it is good at: a short clip with a moving camera and few cuts.
    let moving = detected == Content::Gameplay && content == Content::Gameplay && dur <= 120.0 && (scan.watch.cuts.len() as f64) < dur / 5.0;
    let moving = moving && !o.tuning.skip_motion;
    let tracked = if o.motion || moving {
        let (res, _) = crate::analyze(&mut CpuBackend, src, &AnalysisConfig::default(), &Params::default())?;
        // The two passes must describe the same frames.
        (res.frames.len() == src.frames()).then_some(res)
    } else {
        None
    };
    let selector = match (&tracked, o.motion) {
        (Some(_), true) => "motion",
        (Some(_), false) => "fast+motion",
        _ => "fast",
    };
    // The appearance detector isolates what appeared inside picture-wide motion.
    if tracked.is_none() && scan.onsets.is_empty() {
        let global = scan.global.iter().filter(|g| **g).count() as f64 / scan.frames.max(1) as f64;
        if global > 0.2 && scan.watch.cuts.is_empty() {
            notes.push(format!(
                "{:.0}% of the frames changed picture-wide (camera motion or transitions); small changes inside them are not isolated.",
                global * 100.0
            ));
        }
    }

    crate::util::phase("motion");
    let mut prep = prepare(src, &scan, tracked.as_ref(), o, content, notes)?;
    prep.discontinuities = continuity.finish();
    prep.repeat_details = repeat_details;
    prep.repeat_events = events;
    prep.end = end;
    Ok((prep, selector, audio))
}

fn build(o: &AnalyzeOpts, out_dir: impl FnOnce() -> Result<PathBuf>) -> Result<Built> {
    if o.budget.is_some_and(|b| b < MIN_BUDGET) {
        bail!("--budget-tokens must be at least {MIN_BUDGET}");
    }
    if let Some(w) = &o.extract_wav {
        // Checked before anything runs: the WAV is written while the video is scanned.
        crate::edit::check_output(w, &[&o.video])?;
    }
    crate::util::phase("start");
    let video = crate::media::decode::Video::open(&o.video)?;
    let (mut src, meta) = video::source_of(&video, &o.video);
    drop(video);
    if o.motion && o.scan == ScanMode::Keys {
        bail!("--motion reads every frame: use it with --scan full or auto, not keys");
    }
    // A long video is read at its key frames: minutes faster, and a default budget shows a
    // few dozen tiles of it anyway.
    let keys = match o.scan {
        ScanMode::Keys => true,
        ScanMode::Full => false,
        // A screen recording or a game capture asked for by name is read for its short events.
        ScanMode::Auto => !o.motion && !matches!(o.content, Some(Content::Ui | Content::Gameplay)) && duration(&src) >= LONG_VIDEO_S,
    };
    if let Some(r) = &o.repeat {
        if keys {
            bail!("--repeat-details reads every frame: add --scan full (this video would be read at its key frames)");
        }
        // Before anything is written: the WAV, the output directory (cleaned and filled).
        r.check(&crate::repeats::Claims {
            inputs: vec![o.video.clone()],
            outputs: o.extract_wav.iter().cloned().collect(),
            dirs: vec![o.out.clone()],
            other: None,
        })?;
    }
    let (mut prep, selector, audio) = if keys { keys_prep(&src, o)? } else { full_prep(&mut src, o)? };
    let src = src;
    let dur = duration(&src);
    // A short or small clip can cost less as one frame per second than the default budget.
    // Spending more than that blind alternative would defeat the purpose, so the default
    // budget is held to it, down to the minimum budget. A budget the caller gave is used as
    // given, and the saving never makes a clip impossible to analyze: when the manifest text
    // alone does not fit the held budget, the budget grows to what it needs.
    let asked = o.budget.unwrap_or_else(|| auto_budget(dur));
    let (_, blind) = ffmpeg_1fps_tokens(&src, o.cost);
    let held = if o.budget.is_none() { default_budget(dur, blind) } else { asked };
    crate::util::phase("prepare");
    let out_abs = out_dir()?;
    let fit = |prep: &Prep, budget: u32| fit(&src, &meta, o, (asked, budget), &out_abs, prep, selector, &audio);
    let with_note = |prep: &mut Prep, budget: u32, note: Option<String>| {
        let n = prep.notes.len();
        prep.notes.extend(note);
        let f = fit(prep, budget);
        if f.is_none() {
            prep.notes.truncate(n);
        }
        f
    };
    let hold_note = |b: u32| format!("Short clip: spending was held to {b} tokens, because one frame per second of it costs {blind}.");
    let mut fitted = with_note(&mut prep, held, (held < asked).then(|| hold_note(held)));
    let mut used = held;
    if fitted.is_none() {
        // The smallest budget that works, to within a quarter: each candidate is fitted, so
        // the budget named below is one that succeeds.
        let mut b = held;
        while fitted.is_none() && b < 400_000 {
            b = ((b as f64 * 1.25 / 100.0).ceil() as u32) * 100;
            let note = o.budget.is_none().then(|| {
                format!("The default spending limit of {held} tokens cannot hold this clip's manifest text; {b} were allowed. Pass --budget-tokens to set the limit yourself.")
            });
            fitted = with_note(&mut prep, b, note);
        }
        used = b;
        if let (Some(given), Some(_)) = (o.budget, &fitted) {
            bail!("could not fit this video into {given} tokens: the manifest text alone (events, audio spans, notes) needs more. Run again with --budget-tokens {b}, or without --budget-tokens");
        }
    }
    let Some((mut manifest, mut plan)) = fitted else { bail!("could not fit this video into {held} tokens, nor into 400000: it has too much to list") };
    // When the overview is cut down, name the budget that shows all of it: the smallest, to
    // within a quarter, at which as many sheets and tiles fit as with no limit. It is searched
    // with the note's longest wording in place, so the budget it names holds the note too.
    let overview = |p: &Plan| {
        let sheets = p.images.iter().filter(|i| is_sheet(i)).count();
        let tiles = p.images.iter().map(|i| if let Pic::Grid(t, ..) = &i.pic { t.len() } else { 0 }).sum::<usize>();
        (sheets, tiles, p.reduced.is_none())
    };
    if let Some((_, top)) = fit(&prep, FIT_CEILING) {
        let all = overview(&top);
        if overview(&plan) < all {
            prep.full_budget = Some(FIT_CEILING);
            let mut b = used;
            let mut found = None;
            while b < FIT_CEILING {
                b = ((b as f64 * 1.25 / 100.0).ceil() as u32 * 100).min(FIT_CEILING);
                if fit(&prep, b).is_some_and(|(_, p)| overview(&p) >= all) {
                    found = Some(b);
                    break;
                }
            }
            prep.full_budget = found;
            match fit(&prep, used) {
                Some((m, p)) if found.is_some() => (manifest, plan) = (m, p),
                _ => prep.full_budget = None,
            }
        }
    }
    crate::util::phase("fit");
    Ok(Built { src, prep, plan, manifest, out_abs })
}

/// The largest budget `analyze` grows to or searches.
const FIT_CEILING: u32 = 400_000;

// ---- long videos: key frames only ----

/// Most frames a key-frame scan reads: evenly chosen when a video has more key frames.
const MAX_KEY_SAMPLES: usize = 1500;
/// Most frames read between key frames that are far apart (each costs a decode from its key
/// frame).
const MAX_FILLERS: usize = 512;
/// Width of the grey thumbnails compared between neighbouring frames read.
const KEY_THUMB_W: usize = 64;
/// Mean grey-level difference of two neighbouring thumbnails above which the picture changed
/// between them (a cut, a new slide, a camera that turned). Measured on the long video
/// in docs/bench/long-video.md.
const KEY_CHANGE: f32 = 12.0;

/// The frames a key-frame scan reads, in order: the key frames (at most [`MAX_KEY_SAMPLES`]),
/// and where two of them are more than twice `gap` apart, frames every `gap` in between.
/// Returns them with the number of fillers.
fn key_frames_to_read(src: &VideoSource) -> (Vec<u32>, usize) {
    let n = src.frames();
    let dur = duration(src);
    let mut keys: Vec<u32> = (0..n).filter(|&f| src.key.get(f).copied().unwrap_or(false)).map(|f| f as u32).collect();
    if keys.first() != Some(&0) {
        keys.insert(0, 0);
    }
    if keys.len() > MAX_KEY_SAMPLES {
        keys = (0..MAX_KEY_SAMPLES).map(|k| keys[k * keys.len() / MAX_KEY_SAMPLES]).collect();
    }
    // About 256 frames over the video at the least, never closer than two seconds.
    let gap = (dur / 256.0).max(2.0);
    let mut out: Vec<u32> = vec![];
    let mut fillers = 0;
    for (i, &k) in keys.iter().enumerate() {
        out.push(k);
        let (t0, t1) = (secs(src, k), keys.get(i + 1).map_or(dur, |&f| secs(src, f)));
        if t1 - t0 > 2.0 * gap && fillers < MAX_FILLERS {
            let m = ((t1 - t0) / gap).floor() as usize;
            for j in 1..m {
                let f = frame_at(src, t0 + (t1 - t0) * j as f64 / m as f64).min(n.saturating_sub(1) as u32);
                if f > *out.last().unwrap() && keys.get(i + 1).is_none_or(|&next| f < next) && fillers < MAX_FILLERS {
                    out.push(f);
                    fillers += 1;
                }
            }
        }
    }
    (out, fillers)
}

/// Read only the frames of [`key_frames_to_read`] (and the audio, meanwhile) and lay out
/// contact sheets of them: the picture changes between neighbouring frames read mark scenes;
/// each scene gets a tile, long ones more, up to four sheets of sixteen; with more scenes than
/// that, tiles evenly spread in time.
fn keys_prep(src: &VideoSource, o: &AnalyzeOpts) -> Result<(Prep, &'static str, Value)> {
    let read = || -> Result<(Vec<u32>, Vec<Vec<u8>>, usize)> {
        let (want, fillers) = key_frames_to_read(src);
        let v = crate::media::decode::Video::open(&src.path)?;
        let full = v.info.full_range;
        let (tw, th) = (KEY_THUMB_W, ((KEY_THUMB_W as f64 * src.height as f64 / src.width.max(1) as f64).round() as usize).max(2));
        let idx: Vec<usize> = want.iter().map(|&f| f as usize).collect();
        let mut got: std::collections::BTreeMap<usize, Vec<u8>> = Default::default();
        v.decode(
            &idx,
            tw * th,
            |_, p| crate::media::frame::gray(p, full, tw, th),
            |d, g| {
                got.insert(d, g);
            },
        )?;
        if got.is_empty() {
            bail!("no frame of {} could be decoded", src.path.display());
        }
        let fillers = fillers.min(got.keys().filter(|&&d| !src.key.get(d).copied().unwrap_or(false)).count());
        let (frames, thumbs): (Vec<u32>, Vec<Vec<u8>>) = got.into_iter().map(|(d, g)| (d as u32, g)).unzip();
        Ok((frames, thumbs, fillers))
    };
    let (read, audio) = rayon::join(read, || crate::product::audio_section(&o.video, o.extract_wav.as_deref(), true));
    let (frames, thumbs, fillers) = read?;
    let audio = audio?;
    crate::util::phase("keys+audio");
    let n = src.frames() as u32;
    let end = fast::time_of(src, src.frames());
    let dur = duration(src);
    let diff = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u32).sum::<u32>() as f32 / a.len().max(1) as f32;
    // Scenes: runs of frames read whose neighbours look alike, as ranges of indices into `frames`.
    let mut scenes: Vec<(usize, usize)> = vec![];
    for k in 0..frames.len() {
        match scenes.last_mut() {
            Some(s) if diff(&thumbs[k - 1], &thumbs[k]) <= KEY_CHANGE => s.1 = k,
            _ => scenes.push((k, k)),
        }
    }
    let start_s = |i: usize| secs(src, frames[i]);
    let scene_end_s = |c: usize| scenes.get(c + 1).map_or(dur, |s| start_s(s.0));
    let cap = MAX_SHEETS * MAX_SHEET_TILES;
    let mut picks: Vec<usize> = if scenes.len() <= cap {
        // A tile per scene, and one every `step` seconds of a long scene; `step` grows until
        // the tiles fit.
        let mut step = dur / cap as f64;
        loop {
            let mut p = vec![];
            for (c, &(a, b)) in scenes.iter().enumerate() {
                let len = scene_end_s(c) - start_s(a);
                let m = ((len / step).round() as usize).clamp(1, b + 1 - a);
                p.extend((0..m).map(|j| a + (2 * j + 1) * (b + 1 - a) / (2 * m)));
            }
            if p.len() <= cap {
                break p;
            }
            step *= 1.25;
        }
    } else {
        // More scenes than tiles: the frame read nearest to evenly spaced times.
        (0..cap)
            .map(|k| {
                let t = dur * (k as f64 + 0.5) / cap as f64;
                let i = frames.partition_point(|&f| secs(src, f) < t).min(frames.len() - 1);
                if i > 0 && (start_s(i - 1) - t).abs() < (start_s(i) - t).abs() {
                    i - 1
                } else {
                    i
                }
            })
            .collect()
    };
    picks.dedup();
    let tiles: Vec<Tile> = picks.iter().map(|&i| Tile { frame: frames[i], t: secs(src, frames[i]), tag: None }).collect();
    let sheets = paginate(tiles).into_iter().map(|c| grid_img(src, o.cost, c, "keyframes")).collect();
    let units = scenes.iter().enumerate().map(|(c, &(a, _))| (frames[a], scenes.get(c + 1).map_or(n.saturating_sub(1), |s| frames[s.0] - 1))).collect();
    let sampled = Sampled { frames: frames.len(), fillers, spacing_s: (dur / frames.len().max(1) as f64 * 10.0).round() / 10.0, changes: scenes.len() - 1 };
    let prep = Prep {
        end,
        cands: vec![],
        uncounted: 0,
        shots: vec![],
        sheets,
        transcripts: vec![],
        stutters: vec![],
        repeat_details: None,
        repeat_events: None,
        discontinuities: vec![],
        final_state: None,
        tail_changed: false,
        content: o.content.unwrap_or(Content::General),
        notes: vec![],
        talk: None,
        units,
        unit: "scenes",
        sampled: Some(sampled),
        full_budget: None,
    };
    Ok((prep, "keyframes", audio))
}

const PREVIEW_WIDTH: usize = 1200;
const PREVIEW_FILE: &str = "brief_timeline.png";

pub fn analyze(o: &AnalyzeOpts) -> Result<Value> {
    analyze_output(o, false)
}

/// Return a compact first read and retain the normal full index for follow-up.
pub fn analyze_brief(o: &AnalyzeOpts) -> Result<Value> {
    analyze_output(o, true)
}

const TAIL_WARNING: &str = "Changes detected after the last settled view. Check the final frame for motion or a transition.";

fn tail_changed(w: &crate::watch::WatchOut) -> bool {
    let start = w.states.last().copied().unwrap_or(0) as usize + 1;
    w.delta.iter().skip(start).any(|&d| d > 0.) || w.color_new.iter().skip(start).any(|&c| c > 0.)
}

/// An endpoint question needs the last displayed frame. Use the same
/// steady-state detector as analyze, without tracking, audio or a manifest.
pub fn analyze_final(o: &AnalyzeOpts) -> Result<Value> {
    let src = video::probe(&o.video)?;
    let (w, h) = fast::scan_size(&src);
    let mut watcher = crate::watch::Watch::new(w, h, src.fps, src.width, src.height);
    let n = video::decode_yuv(&o.video, w, h, None, |f, y, u, v| {
        watcher.push(y, u, v, fast::time_of(&src, f));
    })?;
    if n == 0 || n != src.frames() {
        bail!("cannot verify the final state: {n} of {} frames decoded", src.frames());
    }
    let watch = watcher.finish(fast::time_of(&src, n));
    let frame = (n - 1) as u32;
    let (out_w, out_h) = state_size(src.width, src.height, 1024);
    let dir = absolute(&o.out)?;
    let file = "last.png";
    let path = dir.join(file);
    crate::edit::check_output(&path, &[&o.video])?;
    export(&src, &[ExportRequest { frame, roi: None, out_w, out_h }], &[path])?;
    let mut v = json!({"out_dir":dir,"read_first":[file],"image_tokens":o.cost.deliver(out_w,out_h).2,"frame":frame,"t_s":secs(&src,frame)});
    let changed = tail_changed(&watch);
    if changed {
        v["warning"] = json!(TAIL_WARNING);
    }
    if watch.states.last().copied().unwrap_or(0) == 0 || changed {
        v["fallback"] = json!("last_frame");
    }
    Ok(v)
}

fn state_size(w: u32, h: u32, edge: u32) -> (u32, u32) {
    let scale = (edge as f64 / w.max(h) as f64).min(1.);
    (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1))
}

/// Identify an existing whole-frame view. A changed-row strip or a crop
/// might show only part of the state.
fn state_view(img: &Img, frame: u32) -> Option<usize> {
    match &img.pic {
        Pic::Grid(tiles, ..) => tiles.iter().position(|t| t.frame == frame).map(|k| k + 1),
        Pic::Frame if img.frame == frame => Some(0),
        _ => None,
    }
}

#[test]
fn final_screen_uses_complete_views_without_enlargement() {
    assert_eq!(state_size(400, 200, 1024), (400, 200));
    assert_eq!(state_size(1920, 1080, 1024), (1024, 576));
    assert_eq!(state_size(1080, 1920, 1024), (576, 1024));
    let mut img = Img { pic: Pic::Transcript(0), frame: 8, w: 200, h: 100, tokens: 27, event: None, kind: "text" };
    assert_eq!(state_view(&img, 8), None);
    img.pic = Pic::Grid(vec![Tile { frame: 2, t: 0.2, tag: None }, Tile { frame: 8, t: 0.8, tag: None }], 2, None);
    assert_eq!(state_view(&img, 8), Some(2));
    assert_eq!(state_view(&img, 9), None);
}

/// Longest uninterrupted run of equally spaced single-frame repeats.
/// Describe only observations, never extrapolate to the rest of the clip.
fn repeat_cadence(runs: &[(u32, u32)]) -> Option<Value> {
    let mut start = 0;
    let mut best = None;
    let mut count = 4;
    for i in 1..runs.len() {
        if runs[i].1 != 1 || runs[i - 1].1 != 1 {
            start = i;
            continue;
        }
        let step = runs[i].0 - runs[i - 1].0;
        if i > start + 1 && step != runs[i - 1].0 - runs[i - 2].0 {
            start = i - 1;
        }
        if i - start + 1 > count {
            count = i - start + 1;
            best = Some((runs[start].0, runs[i].0, step));
        }
    }
    best.map(|(first, last, step)| json!({"first_frame":first,"last_frame":last,"step_frames":step,"count":count}))
}

#[test]
fn cadence_stops_at_missing_or_multi_frame_repeats() {
    assert_eq!(
        repeat_cadence(&[(1, 1), (3, 1), (9, 1), (15, 1), (21, 1), (27, 1), (39, 1), (45, 2)]),
        Some(json!({"first_frame":3,"last_frame":27,"step_frames":6,"count":5}))
    );
    assert!(repeat_cadence(&[(0, 2), (1, 1), (2, 1), (3, 1), (4, 1)]).is_none());
}

fn analyze_output(o: &AnalyzeOpts, compact: bool) -> Result<Value> {
    let t0 = Instant::now();
    let b = build(o, || absolute(&o.out))?;
    let (src, mut prep, plan, mut m, out_abs) = (b.src, b.prep, b.plan, b.manifest, b.out_abs);
    let events = prep.repeat_events.take();
    start_clean(&out_abs, "manifest.json");
    // Added after the plan is fitted: the opt-in evidence never changes what is selected.
    if let Some(d) = &prep.repeat_details {
        m["repeat_details"] = d.clone();
    }
    if m["coverage"]["file"].is_string() {
        let first = m["read_first"].as_array().unwrap();
        let files = names(&src, &plan.images);
        let full = coverage(&prep.units, plan.images.iter());
        let recommended = coverage(&prep.units, plan.images.iter().zip(&files).filter(|(_, n)| first.iter().any(|f| f == *n)).map(|(i, _)| i));
        let gaps = json!({"index":gap_list(&src,&prep,&full.gaps,true),"recommended":gap_list(&src,&prep,&recommended.gaps,true)});
        write_index(&out_abs, "gaps.json", &gaps)?;
    }
    if m["shots_file"] == SHOTS_FILE {
        write_index(&out_abs, SHOTS_FILE, &json!(shot_list(&src, &prep)))?;
    }
    let paths: Vec<PathBuf> = names(&src, &plan.images).iter().map(|n| out_abs.join(n)).collect();
    // A timeline and its alternate preview show the same frames. The full
    // payload uses the former, the brief payload the latter. Never shrink
    // transcripts or the native crops an agent needs to read an error.
    let preview = plan
        .images
        .iter()
        .find(|i| i.kind == "timeline" && i.w as usize > PREVIEW_WIDTH)
        .filter(|_| compact && o.cost == Profile::Pixel && plan.images.iter().any(|i| i.event.is_some()))
        .and_then(|i| {
            let h = (i.h as usize * PREVIEW_WIDTH).div_ceil(i.w as usize);
            let tokens = o.cost.deliver(PREVIEW_WIDTH as u32, h as u32).2;
            let entry = json!({"file":PREVIEW_FILE,"tokens":tokens});
            // Do not crowd a tight index with optional preview metadata.
            if m["tokens"]["estimated"].as_u64()? + text_tokens(&entry) as u64 + 6 > m["tokens"]["budget_effective"].as_u64()? {
                return None;
            }
            m["brief_preview"] = entry;
            Some(out_abs.join(PREVIEW_FILE))
        });
    render(&src, &prep, &plan.images, &paths, preview.as_deref())?;
    crate::util::phase("render");
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    write_index(&out_abs, "manifest.json", &m)?;
    if !compact {
        if let Some(e) = events {
            e.commit()?;
        }
        return Ok(m);
    }
    let mut b = brief(&m);
    if let Some(run) = repeat_cadence(&prep.stutters) {
        b["repeat_cadence"] = run;
    }
    if prep.talk.as_ref().is_some_and(|t| t.small.is_some()) {
        b["small_text"] = json!(true);
    }
    if plan.dropped > 0
        || prep.stutters.len() > m["stutters"].as_array().unwrap().len()
        || m.get("visual_discontinuities_total").is_some()
        || m.get("localized_transitions_total").is_some()
        || prep.sheets.len() > m["sheets"].as_array().unwrap().len()
        || plan.events.len() > b["top_events"].as_array().unwrap().len()
        || m["coverage"]["recommended"]["gaps_total"].as_u64().unwrap_or(0) > 0
    {
        b["omissions"] = json!(true);
    }
    if let Some(e) = events {
        e.commit()?;
    }
    Ok(b)
}

#[test]
fn brief_keeps_audio_error_and_points_to_unpictured_title() {
    let b = brief(&json!({"sheets":[],"images":[],"events":[],"stutters":[],"read_first":[],
        "title_window":{"frame":4,"uncertain":true},"audio":{"error":"unsupported"}}));
    assert_eq!(b["audio"]["error"], "unsupported");
    assert!(b["title_window"]["inspect"].as_str().unwrap().contains("--frame 4"));
    assert_eq!(b["title_window"]["uncertain"], true);
}

/// First read of an analyze result. The on-disk index remains the source
/// for every event, exact frame, audio span and budget decision.
fn brief(m: &Value) -> Value {
    let sheets = m["sheets"].as_array().unwrap();
    let first = m["read_first"].as_array().unwrap();
    let display =
        |s: &Value| if s["kind"] == "timeline" && m["brief_preview"].is_object() { PREVIEW_FILE.to_string() } else { s["file"].as_str().unwrap().to_owned() };
    let mut recommended = first.clone();
    for s in sheets {
        if let Some(f) = recommended.iter_mut().find(|f| **f == s["file"]) {
            *f = json!(display(s));
        }
    }
    let mut out = json!({
        "out_dir":m["out_dir"], "manifest":"manifest.json",
        "profile":m["profile"], "summary":m["summary"],
        "duration_s":m["video"]["duration_s"], "read_first":recommended,
        "sheets_total":sheets.len()
    });
    let image_tokens: u64 = sheets
        .iter()
        .chain(m["images"].as_array().unwrap())
        .chain(m.get("brief_preview"))
        .filter(|i| recommended.contains(&i["file"]))
        .filter_map(|i| i["tokens"].as_u64())
        .sum();
    out["image_tokens"] = json!(image_tokens);
    for k in [
        "title_window",
        "coverage",
        "uncovered",
        "final_state",
        "stutter_totals",
        "visual_discontinuities",
        "visual_discontinuities_total",
        "localized_transitions",
        "localized_transitions_total",
        "repeat_details",
    ] {
        if let Some(v) = m.get(k) {
            out[k] = v.clone();
        }
    }
    for s in sheets.iter().filter(|s| first.contains(&s["file"])) {
        let file = display(s);
        if let Some(times) = s.get("tiles_t_s").or_else(|| s.get("blocks_t_s")) {
            out["times_s"][&file] = times.clone();
        }
        if let Some(from) = s.get("tiles_from_s") {
            out["from_s"][&file] = from.clone();
        }
    }
    // Keep recommended events first, followed by the highest-scoring
    // remaining events. Never mistake these few for the whole list.
    let mut events: Vec<_> = m["events"].as_array().unwrap().iter().filter(|e| m["profile"] != "talk" || first.contains(&e["image"])).collect();
    events.sort_by_key(|e| (first.iter().position(|f| f == &e["image"]).unwrap_or(usize::MAX), std::cmp::Reverse(e["score"].as_u64().unwrap_or(0))));
    out["top_events"] = Value::Array(
        events
            .into_iter()
            .take(3)
            .map(|e| {
                let mut v = e.clone();
                v.as_object_mut()
                    .unwrap()
                    .retain(|k, _| matches!(k.as_str(), "id" | "start_s" | "end_s" | "kind" | "color" | "where" | "persistent" | "image"));
                v
            })
            .collect(),
    );
    // The ordered file list already carries these paths. Use one-based
    // references like the title tile number, including for transcript events.
    for e in out["top_events"].as_array_mut().unwrap() {
        if let Some(image) = e.as_object_mut().unwrap().remove("image") {
            if let Some(k) = first.iter().position(|file| *file == image) {
                e["file_no"] = json!(k + 1);
            }
        }
    }
    if m["profile"] != "talk" && m["coverage"]["recommended"]["gaps_total"] == 0 {
        // With all units in read_first both gap lists are empty.
        out["coverage"] = json!({"gaps_total":0});
    }
    if let Some(stutter) = m["stutters"].as_array().unwrap().iter().max_by_key(|s| s["frames"].as_u64()) {
        out["longest_stutter"] = stutter.clone();
    }
    if let Some(audio) = m.get("audio") {
        let mut a = audio.clone();
        if let Some(map) = a.as_object_mut() {
            map.retain(|k, _| matches!(k.as_str(), "is_muted" | "peak_db" | "clipping_count" | "error"));
        }
        out["audio"] = a;
    }
    let title = &m["title_window"];
    if let Some(f) = title["frame"].as_u64() {
        if !["zoom", "sheet"].iter().any(|k| recommended.contains(&title[*k])) {
            out["title_window"]["inspect"] = json!(format!("retina inspect <video> --frame {f} --out <dir> --json"));
        }
    }
    out
}

pub fn analyze_text(v: &Value) -> String {
    let t = &v["tokens"];
    let mut s = format!(
        "{}\nprofile {} ({} selector), ~{} of {} tokens ({} images + {} manifest); ffmpeg fps=1 would cost ~{}\n",
        v["summary"].as_str().unwrap_or(""),
        v["profile"].as_str().unwrap_or(""),
        v["selector"].as_str().unwrap_or(""),
        t["estimated"],
        if t["budget_effective"].is_null() { &t["budget"] } else { &t["budget_effective"] },
        t["images"],
        t["manifest"],
        t["ffmpeg_1fps"],
    );
    for sh in v["sheets"].as_array().into_iter().flatten() {
        let n = sh["tiles_t_s"].as_array().or(sh["blocks_t_s"].as_array()).map(|a| a.len()).unwrap_or(0);
        s += &format!("  sheet {} ({}, {n} parts)\n", sh["file"].as_str().unwrap_or(""), sh["kind"].as_str().unwrap_or(""));
    }
    for e in v["events"].as_array().into_iter().flatten() {
        let bbox = e["bbox_xywh"].as_array().map(|b| format!(" at {},{},{},{}", b[0], b[1], b[2], b[3])).unwrap_or_default();
        s += &format!(
            "  {:>4} {:<13} {:.3}s..{:.3}s{}{}{}\n",
            e["id"].as_str().unwrap_or(""),
            e["kind"].as_str().unwrap_or(""),
            e["start_s"].as_f64().unwrap_or(0.0),
            e["end_s"].as_f64().unwrap_or(0.0),
            if e["persistent"] == true { " (stays)" } else { "" },
            bbox,
            e["image"].as_str().map(|i| format!("  -> {i}")).unwrap_or_default()
        );
    }
    for st in v["stutters"].as_array().into_iter().flatten() {
        s += &format!("  stutter at {:.3}s: {} repeated frames\n", st["t_s"].as_f64().unwrap_or(0.0), st["frames"]);
    }
    if v["repeat_details"].is_object() {
        s += &crate::repeats::text(&v["repeat_details"]);
    }
    for c in v["visual_discontinuities"].as_array().into_iter().flatten() {
        s += &format!("  visual discontinuity ({}) at {}s..{}s\n", c["transition"].as_str().unwrap_or(""), c["start_s"], c["end_s"]);
    }
    for c in v["localized_transitions"].as_array().into_iter().flatten() {
        s += &format!("  localized {} at {}s..{}s\n", c["transition"].as_str().unwrap_or(""), c["start_s"], c["end_s"]);
    }
    let n = v["images"].as_array().map(|a| a.len()).unwrap_or(0) + v["sheets"].as_array().map(|a| a.len()).unwrap_or(0);
    s += &format!("{n} images in {} ({} ms); index: manifest.json\n", v["out_dir"].as_str().unwrap_or(""), v["elapsed_ms"]);
    s
}
