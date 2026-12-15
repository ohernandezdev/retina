//! Presentations: which frames show a talk.
//!
//! A talk is a row of pictures that hold still: a title card, a slide, the speaker, a demo.
//! A new picture starts at a cut or at a step change ([`crate::watch`]: a slide that changes
//! next to a speaker is not a cut). Each picture is shown once it has settled, not at a fixed
//! point of its length, so a title card that is up for two seconds after a cut is pictured
//! like a slide that stays for a minute. This module is the part of that which needs no
//! video: the pictures, the frames that show them, which of them to keep when there are more
//! than tiles, where the text on a frame is, and what was left unpictured.

use crate::fast::Scan;

/// The opening: where the title is looked for and where tiles are dense, seconds.
pub const OPENING_S: f64 = 60.0;

/// A frame that shows one picture of the talk.
#[derive(Clone, Debug, PartialEq)]
pub struct Slide {
    pub frame: u32,
    /// First frame of the picture it shows.
    pub from: u32,
    /// Seconds of video this tile stands for.
    pub span: f64,
    /// Never dropped for want of room (the title).
    pub keep: bool,
    /// In the opening.
    pub opening: bool,
}

/// The pictures of a video: `(first frame, last frame)` between one cut or step change and
/// the next. Changes closer together than `gap` frames are one.
pub fn pictures(cuts: &[u32], steps: &[u32], frames: u32, gap: u32) -> Vec<(u32, u32)> {
    if frames == 0 {
        return vec![];
    }
    let mut b: Vec<u32> = cuts.iter().chain(steps).copied().filter(|&f| f > 0 && f < frames).collect();
    b.sort_unstable();
    let mut bounds = vec![0u32];
    for f in b {
        if f >= bounds[bounds.len() - 1] + gap.max(1) {
            bounds.push(f);
        }
    }
    bounds.push(frames);
    bounds.windows(2).map(|w| (w[0], w[1] - 1)).collect()
}

/// The sharpest frame within `win` frames of `f`, inside `[lo, hi]`; ties go to `f`.
fn sharpest(scan: &Scan, f: u32, win: u32, lo: u32, hi: u32) -> u32 {
    let (a, b) = (f.saturating_sub(win).max(lo), (f + win).min(hi).max(lo));
    let s = |x: u32| scan.sharp.get(x as usize).copied().unwrap_or(0.0);
    (a..=b).fold(f.clamp(a, b), |best, x| if s(x) > s(best) * 1.02 { x } else { best })
}

/// The frame that shows a picture which never reached a steady state: the first one, from a
/// quarter of a second in, after which nothing moved for a quarter of a second (a card that
/// faded in is shown once it is there), looked for over three seconds; else half a second in.
fn settled(scan: &Scan, s: u32, e: u32, fps: f64) -> u32 {
    let quarter = ((0.25 * fps) as u32).max(1);
    let calm = |f: u32| (f..=f + quarter).all(|g| g <= e && scan.delta.get(g as usize).is_some_and(|d| *d < 0.15));
    let limit = (s + (3.0 * fps) as u32).min(e);
    match (s + quarter..=limit).find(|&f| calm(f)) {
        Some(f) => f + quarter / 2,
        None => {
            let wait = ((0.5 * fps) as u32).min((e - s) * 35 / 100);
            sharpest(scan, s + wait, quarter, s + wait / 2, e)
        }
    }
}

/// The frames that show the pictures, in time order. A picture is shown on the last frame on
/// which it settled (the slide with all its lines); one that never settled, half a second in.
/// A picture that stays long and keeps changing (a demo, a camera) gets more frames, `fill`
/// seconds apart: its earlier settled states, or evenly spaced frames when it never settles.
/// In the opening the spacing is three seconds. `time` gives the second at which a frame is
/// shown, `end` the second at which the video ends.
pub fn slides(scan: &Scan, pics: &[(u32, u32)], fps: f64, time: &dyn Fn(u32) -> f64, end: f64) -> Vec<Slide> {
    let quarter = ((0.25 * fps) as u32).max(1);
    let late_fill = (end / 40.0).max(8.0);
    let mut out: Vec<Slide> = vec![];
    for (k, &(s, e)) in pics.iter().enumerate() {
        let t0 = time(s);
        let t1 = pics.get(k + 1).map(|p| time(p.0)).unwrap_or(end);
        let opening = t0 < OPENING_S;
        let fill = if opening { 3.0 } else { late_fill };
        let inside: Vec<u32> = scan.watch.states.iter().copied().filter(|&f| f > s && f <= e).collect();
        let mut frames: Vec<u32> = vec![];
        if let Some(&last) = inside.last() {
            let mut prev = f64::NEG_INFINITY;
            for &f in &inside[..inside.len() - 1] {
                if time(f) - prev >= fill && time(last) - time(f) >= fill {
                    frames.push(f);
                    prev = time(f);
                }
            }
            frames.push(last);
        } else {
            let n = (e - s) as usize;
            let moving = n > 0 && scan.delta.iter().skip(s as usize + 1).take(n).sum::<f32>() / n as f32 >= 0.3;
            // Footage that never settles is not denser in the opening: a title over it is
            // looked for separately, frame by frame.
            let parts = if moving && t1 - t0 > 2.0 * late_fill { ((t1 - t0) / (2.0 * late_fill)).round() as u32 } else { 1 };
            if parts <= 1 {
                frames.push(settled(scan, s, e, fps));
            } else {
                for j in 0..parts {
                    let f = s + ((e - s) as f64 * (j as f64 + 0.5) / parts as f64) as u32;
                    frames.push(sharpest(scan, f, quarter, s, e));
                }
            }
        }
        frames.dedup();
        for (j, &f) in frames.iter().enumerate() {
            let a = if j == 0 { t0 } else { time(f) };
            let b = frames.get(j + 1).map(|&g| time(g)).unwrap_or(t1);
            out.push(Slide { frame: f, from: s, span: (b - a).max(0.0), keep: false, opening: time(f) < OPENING_S });
        }
    }
    out
}

/// The `n` slides to show when there are more. The slide that stands for the least time goes
/// first and a neighbour stands for that time too, so a burst of short shots thins out to a
/// few tiles spread over it instead of taking the sheet or vanishing from it, and a slide
/// that stayed long stays. Opening slides count double; a slide marked `keep` is never
/// dropped.
pub fn select(slides: &[Slide], n: usize) -> Vec<Slide> {
    let mut v: Vec<(Slide, f64)> = slides.iter().map(|s| (s.clone(), s.span * if s.opening { 2.0 } else { 1.0 })).collect();
    while v.len() > n.max(1) {
        let Some(i) = (0..v.len()).filter(|&i| !v[i].0.keep).min_by(|&a, &b| v[a].1.total_cmp(&v[b].1)) else { break };
        let (gone, w) = v.remove(i);
        // Its time goes to the neighbour that stands for less: short shots gather among
        // themselves instead of all falling to the long slide before them.
        let j = match (i.checked_sub(1), i < v.len()) {
            (Some(a), true) => Some(if v[a].1 <= v[i].1 { a } else { i }),
            (Some(a), false) => Some(a),
            (None, true) => Some(i),
            (None, false) => None,
        };
        if let Some(j) = j {
            v[j].1 += w;
            v[j].0.span += gone.span;
        }
    }
    v.into_iter().map(|(s, _)| s).collect()
}

/// Give a picture held for at least three seconds a place before spending a second
/// tile on a long demo. If these representatives alone overflow, thin as usual.
pub fn overview(slides: &[Slide], n: usize) -> Vec<Slide> {
    let mut candidates = slides.to_vec();
    for group in candidates.chunk_by_mut(|a, b| a.from == b.from) {
        if !group.iter().any(|s| s.keep) && group.iter().map(|s| s.span).sum::<f64>() >= 3.0 {
            group.iter_mut().max_by(|a, b| a.span.total_cmp(&b.span)).unwrap().keep = true;
        }
    }
    if candidates.iter().filter(|s| s.keep).count() > n {
        return select(slides, n);
    }
    select(&candidates, n)
}

/// A line of text on a frame, in pixels: rows `y0..y1`, columns `x0..x1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextLine {
    pub y0: u32,
    pub y1: u32,
    pub x0: u32,
    pub x1: u32,
}

impl TextLine {
    pub fn height(&self) -> u32 {
        self.y1 - self.y0
    }
    pub fn width(&self) -> u32 {
        self.x1 - self.x0
    }
}

/// Whether a frame `w` by `h` shows text of the size of a title or a heading: a line at
/// least a seventieth of the picture tall and an eighth of it wide. A name badge, a plaque
/// on a lectern or a logo in a corner is smaller than that.
pub fn prominent(lines: &[TextLine], w: u32, h: u32) -> bool {
    lines.iter().any(|l| l.height() >= (h / 70).max(5) && l.width() >= w / 8)
}

/// A title card: text of a title's size and little else, five lines at most (a title, a
/// name, a place, a date). A slide with a heading over its points, a page or an application
/// window has more.
pub fn title_card(lines: &[TextLine], w: u32, h: u32) -> bool {
    // A heading along the top edge with a few bullets below is still a content slide.
    lines.len() <= 5 && lines.iter().find(|l| prominent(std::slice::from_ref(l), w, h)).is_some_and(|l| l.y0 >= h / 5)
}

/// What a line of text looks like, for telling whether two frames show the same line: its
/// mean brightness in 48 columns from its left end to its right end.
pub type LineShape = [u8; 48];

/// The shape of `line` on a frame.
pub fn line_shape(luma: &[u8], w: usize, line: &TextLine) -> LineShape {
    let mut out = [0u8; 48];
    let (x0, x1, y0, y1) = (line.x0 as usize, (line.x1 as usize).min(w), line.y0 as usize, line.y1 as usize);
    if x1 <= x0 || y1 <= y0 || luma.len() < y1 * w {
        return out;
    }
    for (k, o) in out.iter_mut().enumerate() {
        let a = x0 + k * (x1 - x0) / 48;
        let b = (x0 + (k + 1) * (x1 - x0) / 48).max(a + 1);
        let sum: u32 = (y0..y1).map(|y| luma[y * w + a..y * w + b].iter().map(|p| *p as u32).sum::<u32>()).sum();
        *o = (sum / ((y1 - y0) * (b - a).max(1)) as u32) as u8;
    }
    out
}

/// Whether two shapes are the same line of text: their columns rise and fall together
/// (correlation of 0.85 or more). Other words of the same length do not.
fn same_shape(a: &LineShape, b: &LineShape) -> bool {
    let mean = |s: &LineShape| s.iter().map(|v| *v as f64).sum::<f64>() / 48.0;
    let (ma, mb) = (mean(a), mean(b));
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64 - ma, *y as f64 - mb);
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    aa > 0.0 && bb > 0.0 && ab / (aa * bb).sqrt() >= 0.85
}

/// The lines of text on a frame with their shapes.
#[derive(Clone, Copy)]
pub struct Text<'a> {
    pub lines: &'a [TextLine],
    pub shapes: &'a [LineShape],
}

/// Whether the text of frame `a` is all still there on frame `b`: every line of `a` has a
/// line of `b` at the same place (to within three pixels up and down and a little more
/// sideways) that looks the same. With as many lines on both it is the same text; with more
/// on `b`, `b` is the same slide a step further (a point that built in), and shows all that
/// `a` did. A speaker who moved beside a slide does not change its lines.
pub fn text_kept(a: Text, b: Text) -> bool {
    !a.lines.is_empty()
        && a.lines.len() == a.shapes.len()
        && b.lines.len() == b.shapes.len()
        && a.lines.len() <= b.lines.len()
        && a.lines.iter().zip(a.shapes).all(|(x, sx)| {
            let side = (x.width() / 20).max(8);
            b.lines.iter().zip(b.shapes).any(|(y, sy)| {
                x.y0.abs_diff(y.y0) <= 3 && x.y1.abs_diff(y.y1) <= 3 && x.x0.abs_diff(y.x0) <= side && x.x1.abs_diff(y.x1) <= side && same_shape(sx, sy)
            })
        })
}

/// Whether frame `b` can stand for frame `a` as well. `share` is the share of blocks in
/// which their small copies differ ([`changed_share`]), `one_picture` whether nothing cut or
/// stepped between them. Two frames of one picture that look alike; the same lines of text
/// with little else changed (a step that was the speaker, not the slide); or the same slide
/// with more points on it.
pub fn stands_for(a: Text, b: Text, share: f64, one_picture: bool) -> bool {
    let alike = 30.0 * share <= 1.0;
    (one_picture && alike) || (text_kept(a, b) && if b.lines.len() > a.lines.len() { share <= 0.25 } else { alike || (a.lines.len() >= 2 && share <= 0.1) })
}

/// Consecutive frames that show the same thing become one tile: the later frame (a slide
/// with all its lines), standing for the time of both. `same(a, b)` compares the slides at
/// two positions of `slides`.
pub fn merge_same(slides: &[Slide], same: impl Fn(usize, usize) -> bool) -> Vec<(usize, Slide)> {
    let mut out: Vec<(usize, Slide)> = vec![];
    for (k, s) in slides.iter().enumerate() {
        match out.last_mut() {
            Some((j, prev)) if same(*j, k) => {
                let merged = Slide { frame: s.frame, from: s.from, span: prev.span + s.span, keep: prev.keep || s.keep, opening: prev.opening || s.opening };
                (*j, *prev) = (k, merged);
            }
            _ => out.push((k, s.clone())),
        }
    }
    out
}

/// Lines of text on a frame, found without reading them. Along a row of pixels, a run of
/// glyphs is a run of sharp edges close together. Runs that touch from row to row form a
/// block; inside a block, a line of text is a band of rows that the runs cover about equally
/// far, with barely covered rows (between the lines) above and below. A band is a line when
/// it is a few rows to a sixth of the frame tall, much wider than tall, and its rows start
/// and end at about the same columns: a face, a curtain or a dotted texture has edges too,
/// but not in straight-sided bands. The height of a line found this way is about the height
/// of its lower-case letters.
pub fn text_lines(luma: &[u8], w: usize, h: usize) -> Vec<TextLine> {
    /// One row of a block: the columns its runs span, how many of them they cover, edges.
    #[derive(Clone, Copy)]
    struct Row {
        a: usize,
        b: usize,
        cover: usize,
        edges: u32,
    }
    struct Block {
        y0: usize,
        rows: Vec<Row>,
        /// Runs of the last row, to touch the next one.
        last: Vec<(usize, usize)>,
    }
    if w < 32 || h < 32 || luma.len() < w * h {
        return vec![];
    }
    // Edges further apart than this belong to different runs: a wide space between words.
    let gap = (w / 60).max(12);
    let mut out: Vec<TextLine> = vec![];
    let mut close = |bl: Block| {
        let most = bl.rows.iter().map(|r| r.cover).max().unwrap_or(0);
        let inside = |r: &Row| 5 * r.cover >= 2 * most;
        let mut k = 0;
        while k < bl.rows.len() {
            if !inside(&bl.rows[k]) {
                k += 1;
                continue;
            }
            let k0 = k;
            while k < bl.rows.len() && inside(&bl.rows[k]) {
                k += 1;
            }
            let band = &bl.rows[k0..k];
            let (a, b) = (band.iter().map(|r| r.a).min().unwrap_or(0), band.iter().map(|r| r.b).max().unwrap_or(0));
            let mut spans: Vec<usize> = band.iter().map(|r| r.b - r.a).collect();
            spans.sort_unstable();
            let edges: u32 = band.iter().map(|r| r.edges).sum();
            let rows = band.len();
            if rows >= 5 && rows <= h / 6 && b - a >= 3 * rows && edges as usize >= 6 * rows && 10 * spans[rows / 2] >= 6 * (b - a) {
                out.push(TextLine { y0: (bl.y0 + k0) as u32, y1: (bl.y0 + k) as u32, x0: a as u32, x1: b as u32 + 1 });
            }
        }
    };
    let mut open: Vec<Block> = vec![];
    for y in 0..h {
        let r = &luma[y * w..(y + 1) * w];
        let mut runs: Vec<(usize, usize, u32)> = vec![];
        let mut x = 2;
        while x < w {
            if r[x].abs_diff(r[x - 2]) >= 48 {
                match runs.last_mut() {
                    Some(run) if x - run.1 <= gap => (run.1, run.2) = (x, run.2 + 1),
                    _ => runs.push((x, x, 1)),
                }
                x += 3;
            } else {
                x += 1;
            }
        }
        // Blocks that reach this row, each with the runs that touch it.
        let mut next: Vec<Block> = vec![];
        for (a, b, n) in runs.into_iter().filter(|r| r.2 >= 4 && r.1 - r.0 >= 2 * gap) {
            let touches = |bl: &Block| bl.last.iter().any(|l| a <= l.1 && l.0 <= b);
            let row = Row { a, b, cover: b - a, edges: n };
            // Already continued on this row, or still waiting for it.
            if let Some(bl) = next.iter_mut().find(|bl| bl.rows.len() > 1 && touches(bl)) {
                let last = bl.rows.last_mut().expect("a block has rows");
                *last = Row { a: last.a.min(a), b: last.b.max(b), cover: last.cover + row.cover, edges: last.edges + n };
                bl.last.push((usize::MAX, 0));
                bl.last.push((a, b));
            } else if let Some(i) = open.iter().position(touches) {
                let mut bl = open.swap_remove(i);
                bl.rows.push(row);
                // The previous row's runs stay until this row is done (marked by a sentinel).
                bl.last.push((usize::MAX, 0));
                bl.last.push((a, b));
                next.push(bl);
            } else {
                next.push(Block { y0: y, rows: vec![row], last: vec![(usize::MAX, 0), (a, b)] });
            }
        }
        open.drain(..).for_each(&mut close);
        // Keep only this row's runs for the next row.
        for bl in &mut next {
            let fresh: Vec<(usize, usize)> = bl.last.split(|l| l.0 == usize::MAX).skip(1).flatten().copied().collect();
            bl.last = fresh;
        }
        open = next;
    }
    open.into_iter().for_each(&mut close);
    // One line found as two blocks side by side (a wide space, a run that joined only one of
    // them) is one line.
    let mut k = 0;
    while k < out.len() {
        let a = out[k];
        let joins = |b: &TextLine| {
            let rows = a.y1.min(b.y1).saturating_sub(a.y0.max(b.y0));
            2 * rows >= a.height().min(b.height()) && a.x0 <= b.x1 + 2 * gap as u32 && b.x0 <= a.x1 + 2 * gap as u32
        };
        match (k + 1..out.len()).find(|&j| joins(&out[j])) {
            Some(j) => {
                let b = out.swap_remove(j);
                out[k] = TextLine { y0: a.y0.min(b.y0), y1: a.y1.max(b.y1), x0: a.x0.min(b.x0), x1: a.x1.max(b.x1) };
            }
            None => k += 1,
        }
    }
    // Text stands on a clear ground: within about one letter height above and below the
    // band there is a row with next to no edges (the space between lines; the frame's border
    // counts). A texture goes on.
    let edges = |y: usize, x0: usize, x1: usize| {
        let r = &luma[y * w..(y + 1) * w];
        let (mut n, mut x) = (0u32, x0.max(2));
        while x < x1.min(w) {
            if r[x].abs_diff(r[x - 2]) >= 48 {
                n += 1;
                x += 3;
            } else {
                x += 1;
            }
        }
        n
    };
    out.retain(|l| {
        let (y0, y1, x0, x1) = (l.y0 as usize, l.y1 as usize, l.x0 as usize, l.x1 as usize);
        let rows = y1 - y0;
        let mean = (y0..y1).map(|y| edges(y, x0, x1)).sum::<u32>() as usize / rows;
        let clear = |y: usize| 10 * edges(y, x0, x1) as usize <= mean;
        let (near, far) = (rows / 2, rows + rows / 4 + 1);
        let above = y0 < far || (y0 - far..=y0 - near.max(1)).any(clear);
        let below = y1 + far > h || (y1 + near..y1 + far).any(clear);
        above && below
    });
    out.sort_by_key(|l| (l.y0, l.x0));
    out
}

/// The height of the small text on a frame: the lower quartile of its lines' heights. `None`
/// when it has no line of text.
pub fn small_text(lines: &[TextLine]) -> Option<u32> {
    let mut h: Vec<u32> = lines.iter().map(|l| l.height()).collect();
    h.sort_unstable();
    (!h.is_empty()).then(|| h[h.len() / 4])
}

/// Whether two small greyscale pictures of the same size show different things: more than
/// one block in thirty differs by more than twelve grey levels on average. A speaker who
/// shifts is not a different picture; a caption that appears is.
pub fn differs(a: &[u8], b: &[u8], w: usize, h: usize) -> bool {
    30.0 * changed_share(a, b, w, h) > 1.0
}

/// The share of 8x8 blocks of two small greyscale pictures of the same size that differ by
/// more than twelve grey levels on average.
pub fn changed_share(a: &[u8], b: &[u8], w: usize, h: usize) -> f64 {
    const B: usize = 8;
    let (gw, gh) = (w / B, h / B);
    if gw == 0 || gh == 0 || a.len() < w * h || b.len() < w * h {
        return (a != b) as u8 as f64;
    }
    let mut changed = 0;
    for gy in 0..gh {
        for gx in 0..gw {
            let mut d = 0u32;
            for y in gy * B..(gy + 1) * B {
                for x in gx * B..(gx + 1) * B {
                    d += a[y * w + x].abs_diff(b[y * w + x]) as u32;
                }
            }
            changed += (d > 12 * (B * B) as u32) as usize;
        }
    }
    changed as f64 / (gw * gh) as f64
}

/// Runs of units (shots, states, pictures; `(first frame, last frame)` each, in order) that
/// no shown frame falls into: `(first unit, last unit)` of every run. `shown` is sorted.
pub fn uncovered(units: &[(u32, u32)], shown: &[u32]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = vec![];
    for (k, &(s, e)) in units.iter().enumerate() {
        let i = shown.partition_point(|&f| f < s);
        if shown.get(i).is_some_and(|&f| f <= e) {
            continue;
        }
        match out.last_mut() {
            Some(l) if l.1 + 1 == k => l.1 = k,
            _ => out.push((k, k)),
        }
    }
    out
}

/// A slide has a distinct heading, separated from smaller body lines.
/// Repeated navigation labels across the same top bar are a poor match.
pub(crate) fn deck_layout(lines: &[TextLine], h: u32) -> bool {
    let Some(head) = lines.first() else { return false };
    head.y0 < h / 4
        && head.height() >= h / 60
        && lines.iter().skip(1).all(|line| line.y0 >= head.y1)
        && (lines.iter().skip(1).filter(|line| line.y0 >= head.y1+h/16 && 5*line.height()<=4*head.height()).count()>=2 ||
            // A sparse slide can also have three large, widely separated lines.
            (lines.len()>=3 && lines.iter().all(|l| l.height()>=h/30) && lines.windows(2).all(|p|p[1].y0>=p[0].y1+h/16)))
}

#[test]
fn deck_heading_needs_body_lines_and_no_navigation_row() {
    let line = |y0, height| TextLine { x0: 20, x1: 400, y0, y1: y0 + height };
    let page = [line(30, 22), line(105, 12), line(155, 12)];
    assert!(deck_layout(&page, 360));
    assert!(!deck_layout(&page[..1], 360));
    assert!(!deck_layout(&[page[0], page[0], page[1], page[2]], 360));
    assert!(!deck_layout(&[line(110, 15), line(185, 13)], 360));
}
