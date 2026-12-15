//! Many moments in one image: contact sheets with the time burned into every tile, transcript
//! sheets for text that streams and scrolls, and before/at/after panels for one event.
//!
//! One sheet costs an agent one read. Twelve separate frames cost twelve.

use crate::backend::{ComputeBackend, ExportRequest, VideoSource};
use crate::cpu::CpuBackend;
use crate::gen::{text, Canvas};
use crate::util::{Rect, Rgb};
use anyhow::Result;

/// Widest image that image models take without shrinking it.
pub const MAX_EDGE: u32 = 1568;
const INK: [u8; 3] = [255, 255, 255];
const PAPER: [u8; 3] = [16, 16, 16];
/// Cap height of the burned-in labels, pixels.
const CAP: f32 = 11.0;
const BAR: usize = 20;

/// `12.45s` under a minute, `1:05.20` from there on: the precision of the manifest's times
/// at two decimals, so that a tile can be told from its neighbour.
pub fn stamp(t: f64) -> String {
    let t = (t.max(0.0) * 100.0).round() / 100.0;
    if t < 60.0 {
        format!("{t:.2}s")
    } else {
        format!("{}:{:05.2}", (t / 60.0) as u32, t % 60.0)
    }
}

/// Width of `s` at the label size (monospace).
fn label_width(s: &str) -> usize {
    crate::gen::text_width(CAP, s) as usize
}

/// A label on a dark box with its top-left corner at `(x, y)`.
fn burn(img: &mut Rgb, x: usize, y: usize, s: &str) {
    let w = label_width(s) + 8;
    Canvas(img).rect_alpha(Rect::new(x as i32, y as i32, (x + w) as i32, (y + BAR) as i32), [0, 0, 0], 0.78);
    text(img, x as i32 + 4, y as i32 + 5, CAP, INK, s);
}

fn paste(dst: &mut Rgb, src: &Rgb, x: usize, y: usize) {
    for r in 0..src.h.min(dst.h.saturating_sub(y)) {
        let n = src.w.min(dst.w.saturating_sub(x));
        dst.data[((y + r) * dst.w + x) * 3..((y + r) * dst.w + x + n) * 3].copy_from_slice(&src.data[r * src.w * 3..(r * src.w + n) * 3]);
    }
}

fn blank(w: usize, h: usize) -> Rgb {
    let mut img = Rgb::new(w, h);
    for p in img.data.chunks_exact_mut(3) {
        p.copy_from_slice(&PAPER);
    }
    img
}

/// Fetch frames (or one region of them) at a given size, a few at a time, and hand each on.
pub(crate) fn fetch(src: &VideoSource, frames: &[u32], roi: Option<Rect>, w: u32, h: u32, mut each: impl FnMut(usize, Rgb)) -> Result<()> {
    let mut be = CpuBackend;
    for (c, chunk) in frames.chunks(8).enumerate() {
        let reqs: Vec<ExportRequest> = chunk.iter().map(|&f| ExportRequest { frame: f, roi, out_w: w, out_h: h }).collect();
        for (k, img) in be.export(src, &reqs)?.into_iter().enumerate() {
            each(c * 8 + k, img);
        }
    }
    Ok(())
}

/// One tile of a contact sheet.
#[derive(Clone, Debug)]
pub struct Tile {
    pub frame: u32,
    /// Seconds from the first frame.
    pub t: f64,
    /// Printed before the time, for example a shot number.
    pub tag: Option<String>,
}

/// Layout of a contact sheet: `(sheet width, sheet height, tile width, tile height)`.
pub fn grid_size(region: (u32, u32), n: usize, cols: usize, tile_w: Option<u32>) -> (u32, u32, u32, u32) {
    let cols = cols.clamp(1, n.max(1)) as u32;
    let rows = (n.max(1) as u32).div_ceil(cols);
    // Tiles are never enlarged; by default the sheet is as wide as a model reads at full size.
    let tw = tile_w.unwrap_or((MAX_EDGE - 2 * (cols - 1)) / cols).min(region.0).max(16);
    let th = ((tw as f64 * region.1 as f64 / region.0.max(1) as f64).round() as u32).max(8);
    (cols * tw + (cols - 1) * 2, rows * th + (rows - 1) * 2, tw, th)
}

/// A grid of frames (or of one region of them), each with its time in the top-left corner.
pub fn grid(src: &VideoSource, tiles: &[Tile], cols: usize, tile_w: Option<u32>, roi: Option<Rect>) -> Result<Rgb> {
    let region = roi.map(|r| (r.w() as u32, r.h() as u32)).unwrap_or((src.width, src.height));
    let (w, h, tw, th) = grid_size(region, tiles.len(), cols, tile_w);
    let cols = cols.clamp(1, tiles.len().max(1));
    let mut sheet = blank(w as usize, h as usize);
    let frames: Vec<u32> = tiles.iter().map(|t| t.frame).collect();
    fetch(src, &frames, roi, tw, th, |k, img| {
        let (x, y) = ((k % cols) * (tw as usize + 2), (k / cols) * (th as usize + 2));
        paste(&mut sheet, &img, x, y);
        let label = match &tiles[k].tag {
            Some(tag) => format!("{tag} {}", stamp(tiles[k].t)),
            None => stamp(tiles[k].t),
        };
        burn(&mut sheet, x, y, &label);
    })?;
    Ok(sheet)
}

/// The same region on several frames, side by side at native resolution, each under its time:
/// what was there before, the event, what was there after.
pub fn panels(src: &VideoSource, roi: Rect, frames: &[(u32, f64, &str)]) -> Result<Rgb> {
    let (pw, ph) = (roi.w() as usize, roi.h() as usize);
    let n = frames.len().max(1);
    let mut out = blank(n * pw + (n - 1) * 4, ph + BAR);
    let idx: Vec<u32> = frames.iter().map(|f| f.0).collect();
    fetch(src, &idx, Some(roi), pw as u32, ph as u32, |k, img| {
        let x = k * (pw + 4);
        paste(&mut out, &img, x, BAR);
        let full = format!("{} {}", frames[k].2, stamp3(frames[k].1));
        text(&mut out, x as i32 + 3, 5, CAP, INK, if label_width(&full) + 6 <= pw { &full } else { frames[k].2 });
    })?;
    Ok(out)
}

/// Milliseconds matter between neighbouring frames.
fn stamp3(t: f64) -> String {
    format!("{t:.3}s")
}

/// Size of a [`panels`] image.
pub fn panels_size(roi: &Rect, n: usize) -> (u32, u32) {
    ((n.max(1) as i32 * roi.w() + (n.max(1) as i32 - 1) * 4) as u32, roi.h() as u32 + BAR as u32)
}

// ---- transcripts ----

/// Per-row signature of a frame: mean luma in 32-pixel bins, pooled over three rows. The
/// pooling makes two copies of the same text compare equal when one was scrolled by a
/// fraction of a pixel, as screen recordings of scaled displays do.
fn rows(img: &Rgb) -> Vec<Vec<u8>> {
    let bins = img.w.div_ceil(32);
    let raw: Vec<Vec<u32>> = (0..img.h)
        .map(|r| {
            let row = &img.data[r * img.w * 3..(r + 1) * img.w * 3];
            (0..bins)
                .map(|b| {
                    let (a, e) = (b * 32, ((b + 1) * 32).min(img.w));
                    let sum: u32 = row[a * 3..e * 3].chunks_exact(3).map(|p| (p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8).sum();
                    sum / (e - a) as u32
                })
                .collect()
        })
        .collect();
    (0..img.h)
        .map(|r| {
            let (lo, hi) = (r.saturating_sub(1), (r + 1).min(img.h - 1));
            (0..bins).map(|b| ((lo..=hi).map(|k| raw[k][b]).sum::<u32>() / (hi - lo + 1) as u32) as u8).collect()
        })
        .collect()
}

fn has_content(sig: &[u8]) -> bool {
    let (lo, hi) = sig.iter().fold((255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    hi - lo > 6
}

fn row_diff(p: &[u8], q: &[u8]) -> f64 {
    p.iter().zip(q).map(|(x, y)| x.abs_diff(*y) as u32).sum::<u32>() as f64 / p.len().max(1) as f64
}

/// How far the content of `cur` moved up against `before`, in rows (negative: down), and how
/// well the two then agree (mean grey-level difference over the rows with content that
/// overlap). `None` when no shift makes them agree: a new screen.
pub fn scroll_between(before: &[Vec<u8>], cur: &[Vec<u8>]) -> Option<(i64, f64)> {
    let h = cur.len().min(before.len()) as i64;
    place(before, cur, -h * 9 / 10, h * 9 / 10)
}

/// The offset `s` in `[lo, hi]` at which row `y` of `cur` best matches row `y + s` of
/// `before`, and the mean difference there. Rows of `before` with no signature are unknown
/// and do not count. `None` when nothing agrees.
fn place(before: &[Vec<u8>], cur: &[Vec<u8>], lo: i64, hi: i64) -> Option<(i64, f64)> {
    let content: Vec<usize> = (0..cur.len()).filter(|&y| has_content(&cur[y])).collect();
    if content.is_empty() {
        return Some((0, 0.0));
    }
    let n_before = before.len() as i64;
    let known: Vec<bool> = before.iter().map(|r| !r.is_empty() && has_content(r)).collect();
    // Only rows with content on both sides count: text that fills an empty area below the
    // old text is new, not a mismatch. Enough of the smaller side must overlap.
    let need = content.len().min(known.iter().filter(|k| **k).count()).max(1) * 3;
    // Coarse search on every third row with content, then exact around the best.
    let cost = |s: i64, step: usize| {
        let (mut sum, mut n) = (0.0, 0usize);
        for &y in content.iter().step_by(step) {
            let z = y as i64 + s;
            if z >= 0 && z < n_before && known[z as usize] {
                sum += row_diff(&cur[y], &before[z as usize]);
                n += 1;
            }
        }
        if n * step * 10 < need || n * step < 8 {
            f64::INFINITY
        } else {
            sum / n as f64
        }
    };
    let c0 = if (lo..=hi).contains(&0) { cost(0, 1) } else { f64::INFINITY };
    let coarse = (lo..=hi).map(|s| (s, cost(s, 3))).min_by(|a, b| a.1.total_cmp(&b.1))?;
    let (best, bc) = (coarse.0 - 3..=coarse.0 + 3).map(|s| (s, cost(s, 1))).min_by(|a, b| a.1.total_cmp(&b.1))?;
    // No move unless it is clearly better than none.
    let (s, c) = if c0 <= bc + 0.3 { (0, c0) } else { (best, bc) };
    // Text that continues agrees within one or two grey levels, more while rows still
    // change; a different screen differs by fifteen and more.
    (c <= 5.0).then_some((s, c))
}

/// One block of a transcript: what one sample added or changed.
#[derive(Clone, Debug)]
pub struct Block {
    pub frame: u32,
    pub t: f64,
    /// Native screen rows `[y0, y1)`, full width, from the first changed row to the last.
    pub y0: u32,
    pub y1: u32,
    /// The whole screen was new (the first picture, or a screen that replaced the last).
    pub full: bool,
}

/// A rendered transcript sheet and the blocks whose rows it shows.
pub struct Transcript {
    pub image: Rgb,
    pub blocks: Vec<Block>,
}

/// One stretch of scrolling content, rebuilt from the samples: native rows in reading order.
struct Section {
    rows: Vec<Vec<u8>>,
    sig: Vec<Vec<u8>>,
    /// Time each row last changed.
    t: Vec<f64>,
    /// Canvas row of the top of the screen.
    top: i64,
    /// Blocks whose rows are in this section, with their first canvas row.
    blocks: Vec<(Block, usize)>,
}

/// Width of the time column on the left of a transcript sheet.
const GUTTER: usize = 64;

/// Read the samples of a screen recording as a transcript. Each sample is placed where its
/// content sits in the scrollback, so text that streamed in and scrolled away is on the sheets
/// once, in reading order, at its own size, with the time each line appeared in the margin. A
/// screen that does not continue the last one (a new page, a cleared terminal) starts a new
/// section. Sheets are at most `max_h` pixels tall.
pub fn transcript(src: &VideoSource, states: &[(u32, f64)], max_h: u32) -> Result<Vec<Transcript>> {
    let w = (src.width as usize).min(MAX_EDGE as usize - GUTTER).min(1344);
    let scale = w as f64 / src.width as f64;
    let mut sections: Vec<Section> = vec![];
    let mut prev: Option<Vec<Vec<u8>>> = None;
    let frames: Vec<u32> = states.iter().map(|s| s.0).collect();
    fetch(src, &frames, None, src.width, src.height, |k, img| {
        let sig = rows(&img);
        let (t, frame) = (states[k].1, states[k].0);
        // Where this screen sits: against the last sample, or failing that (a jump of more
        // than a screen, a frame caught mid-scroll before) anywhere in the scrollback so far.
        let mut found: Option<(i64, f64)> = None;
        if let (Some(p), Some(sec)) = (prev.as_ref(), sections.last()) {
            found =
                scroll_between(p, &sig).map(|(s, c)| (sec.top + s, c)).or_else(|| place(&sec.sig, &sig, -(sig.len() as i64) * 9 / 10, sec.sig.len() as i64));
        }
        let top = found.map(|f| f.0);
        // A frame caught mid-redraw fits only roughly: it may add rows, not overwrite them.
        let rough = found.is_some_and(|f| f.1 > 2.0);
        let fresh = top.is_none();
        if fresh {
            sections.push(Section { rows: vec![], sig: vec![], t: vec![], top: 0, blocks: vec![] });
        }
        let sec = sections.last_mut().unwrap();
        sec.top = top.unwrap_or(0);
        // Scrolled back above the first row: make room.
        if sec.top < 0 {
            let n = (-sec.top) as usize;
            sec.rows.splice(0..0, std::iter::repeat_n(vec![], n));
            sec.sig.splice(0..0, std::iter::repeat_n(vec![], n));
            sec.t.splice(0..0, std::iter::repeat_n(t, n));
            sec.blocks.iter_mut().for_each(|b| b.1 += n);
            sec.top = 0;
        }
        let top = sec.top as usize;
        let need = top + img.h;
        if sec.rows.len() < need {
            sec.rows.resize(need, vec![]);
            sec.sig.resize(need, vec![]);
            sec.t.resize(need, t);
        }
        let (mut first, mut last) = (None, 0);
        for y in 0..img.h {
            let c = top + y;
            let was = !sec.sig[c].is_empty() && has_content(&sec.sig[c]);
            if rough && was {
                continue;
            }
            let d = if sec.sig[c].is_empty() { f64::INFINITY } else { row_diff(&sec.sig[c], &sig[y]) };
            if d > 4.0 && (has_content(&sig[y]) || was) && has_content(&sig[y]) {
                first.get_or_insert(y);
                last = y + 1;
            }
            // The margin shows when a line appeared: set when the row gets content, and again
            // only when it changes for real, not when a redraw shifts it by a pixel.
            if (!was && has_content(&sig[y])) || d > 12.0 {
                sec.t[c] = t;
            }
            sec.rows[c] = img.data[y * img.w * 3..(y + 1) * img.w * 3].to_vec();
            sec.sig[c] = sig[y].clone();
        }
        // A change of a few rows is a caret or a counter, not text.
        if let Some(f) = first.filter(|&f| last - f >= 8) {
            sec.blocks.push((Block { frame, t, y0: f as u32, y1: last as u32, full: fresh }, top + f));
        }
        prev = Some(sig);
    })?;
    // Render each section at sheet scale, blank rows at its ends dropped, and cut it into
    // sheets, preferring to cut on an empty row.
    let mut pages: Vec<(Rgb, Vec<Block>)> = vec![];
    let mut page = Rgb::new(0, 0);
    let mut page_blocks: Vec<Block> = vec![];
    let flush = |page: &mut Rgb, blocks: &mut Vec<Block>, pages: &mut Vec<(Rgb, Vec<Block>)>| {
        if page.h > 0 {
            pages.push((std::mem::replace(page, Rgb::new(0, 0)), std::mem::take(blocks)));
        }
    };
    for sec in sections {
        let Some(a) = (0..sec.rows.len()).find(|&r| !sec.sig[r].is_empty() && has_content(&sec.sig[r])) else { continue };
        let b = (0..sec.rows.len()).rev().find(|&r| !sec.sig[r].is_empty() && has_content(&sec.sig[r])).unwrap() + 1;
        let (a, b) = (a.saturating_sub(6), (b + 6).min(sec.rows.len()));
        let mut canvas = Rgb::new(src.width as usize, b - a);
        for (r, row) in sec.rows[a..b].iter().enumerate() {
            if row.len() == canvas.w * 3 {
                canvas.data[r * canvas.w * 3..(r + 1) * canvas.w * 3].copy_from_slice(row);
            }
        }
        let ch = ((canvas.h as f64 * scale).round() as usize).max(1);
        let scaled = canvas.resize(w, ch);
        let row_of = |sheet_row: usize| a + ((sheet_row as f64 / scale) as usize).min(b - a - 1);
        let empty: Vec<bool> = (0..ch)
            .map(|r| {
                let c = row_of(r);
                sec.sig[c].is_empty() || !has_content(&sec.sig[c])
            })
            .collect();
        let mut y = 0;
        while y < ch {
            let room = (max_h as usize).saturating_sub(page.h + BAR).max(200);
            let mut end = (y + room).min(ch);
            if end < ch {
                // Back up to an empty row within the last tenth.
                if let Some(e) = (end - room / 10..end).rev().find(|&r| empty[r]) {
                    end = e + 1;
                }
            }
            let part = scaled.crop(&Rect::new(0, y as i32, w as i32, end as i32));
            // The section's header bar, then its rows with the times in the margin.
            let header = if y == 0 { BAR } else { 0 };
            let mut piece = blank(GUTTER + w, header + part.h);
            if header > 0 {
                let t0 = sec.blocks.first().map(|b| b.0.t).unwrap_or(sec.t[a]);
                Canvas(&mut piece).rect(Rect::new(0, 0, (GUTTER + w) as i32, BAR as i32), [40, 60, 90]);
                text(&mut piece, 6, 5, CAP, INK, &format!("{}  {}", stamp3(t0), if pages.is_empty() && page.h == 0 { "screen" } else { "new screen" }));
            }
            paste(&mut piece, &part, GUTTER, header);
            // One time per line of text (a run of rows with content): the median of its rows'
            // times, printed when it differs from the line above.
            let mut last_t = f64::NAN;
            let mut r = y;
            while r < end {
                if empty[r] {
                    r += 1;
                    continue;
                }
                let s0 = r;
                while r < end && !empty[r] {
                    r += 1;
                }
                let mut ts: Vec<f64> = (s0..r).map(|q| sec.t[row_of(q)]).collect();
                ts.sort_by(|p, q| p.total_cmp(q));
                let tl = ts[ts.len() / 2];
                if (tl - last_t).abs() >= 0.05 {
                    text(&mut piece, 4, (header + s0 - y) as i32 + 2, 9.0, [150, 190, 255], &stamp(tl));
                }
                last_t = tl;
            }
            // Blocks whose first row is in this piece.
            let mine: Vec<Block> = sec
                .blocks
                .iter()
                .filter(|(_, row)| {
                    let sr = ((row - a.min(*row)) as f64 * scale) as usize;
                    sr >= y && (sr < end || end == ch)
                })
                .map(|(blk, _)| blk.clone())
                .collect();
            if page.h > 0 && page.h + 2 + piece.h > max_h as usize {
                flush(&mut page, &mut page_blocks, &mut pages);
            }
            page_blocks.extend(mine);
            page = if page.h == 0 { piece } else { stack(&page, &piece) };
            if page.h + BAR + 200 > max_h as usize {
                flush(&mut page, &mut page_blocks, &mut pages);
            }
            y = end;
        }
    }
    flush(&mut page, &mut page_blocks, &mut pages);
    Ok(pages.into_iter().filter(|p| !p.1.is_empty() || p.0.h > 0).map(|(image, blocks)| Transcript { image, blocks }).collect())
}

/// `a` above `b`, with a 2-pixel gap.
fn stack(a: &Rgb, b: &Rgb) -> Rgb {
    let mut out = blank(a.w.max(b.w), a.h + 2 + b.h);
    paste(&mut out, a, 0, 0);
    paste(&mut out, b, 0, a.h + 2);
    out
}
