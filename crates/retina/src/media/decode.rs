//! Frame-accurate video reading (H.264, HEVC, VP8, VP9, AV1, FFV1; MP4 or Matroska): the display
//! timeline after the edit list, and decoding of any set of frames, split at entry points over
//! several decoder instances.

use super::codec::{self, Codec, StreamInfo};
use super::frame::{Planes, Yuv};
use super::mp4::{presentation, Kind, Mp4, Unsupported};
use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// Mapped frames one decoder run may hold back to put them in display order (half of what
/// [`Video::decode`] keeps in flight), in bytes.
const HOLD_BYTES: usize = 750_000_000;
/// How many times the samples of a single pass an edit list may make the decoders read. Past
/// the frames a run can hold, showing a group of pictures out of order means decoding it again.
const REDECODE_LIMIT: usize = 8;

/// One decoder run: see [`Video::jobs`].
#[derive(Clone, Copy, Debug)]
struct Job {
    /// Its sample ranges, `Plan::segs[segs.0..segs.1]`: ascending and disjoint, each one
    /// starting at an entry point and decoded by a fresh decoder.
    segs: (usize, usize),
    lo: usize,
    hi: usize,
    /// How many wanted frames it outputs.
    frames: usize,
    /// The decoder gives the frames in another order than they are shown in: the run holds
    /// them back (at most `frames` of them) and no frame is given up for lost before its end.
    held: bool,
}

struct Plan {
    jobs: Vec<Job>,
    segs: Vec<(usize, usize)>,
}

/// A decoded picture as the decoder handed it over: its visible samples (coded crop applied),
/// before any scaling, range change, bit depth reduction, rotation or mirroring.
pub struct NativeView<'a> {
    /// 4:2:0 planes: 8-bit in `y`, `u`, `v`, or the decoder's high bit depth samples in `hi`;
    /// `a` is the alpha plane when the stream's alpha is decoded.
    pub planes: Planes<'a>,
    /// Why these samples are not the stream's own (a hardware decoder, chroma or bit depth the
    /// decoder converted, an alpha plane left undecoded); `None` when they are. Equal derived
    /// samples do not prove the stream's samples equal; unequal ones do prove them unequal (the
    /// same conversion of the same samples gives the same result).
    pub derived: Option<&'static str>,
    pub full_range: bool,
    pub matrix: u32,
    pub bit_depth: u32,
}

pub struct Video {
    pub mp4: Mp4,
    track: usize,
    pub codec: Codec,
    /// What the bitstream says: profile, bit depth, chroma, range, matrix, coded size.
    pub info: StreamInfo,
    /// Display index -> sample index (decode order).
    pub disp: Vec<usize>,
    /// Display index -> presentation time, seconds.
    pub pts: Vec<f64>,
    pub key: Vec<bool>,
    /// Displayed size (rotation applied).
    pub width: u32,
    pub height: u32,
    pub rotation: i32,
    /// Flipped left to right before the rotation (a mirrored track matrix).
    pub mirror: bool,
    /// Size the caller will scale the pictures to (displayed orientation): a hardware decoder
    /// may scale on the GPU to it, and pictures of that size are then handed over as they are.
    pub hw_out: Option<(u32, u32)>,
    /// What hardware decoding to use (`-hwaccel`); `RETINA_HWDEC` by default.
    pub hwaccel: super::hwdec::Request,
    /// Decode the alpha channel too (VP8/VP9 in Matroska: the BlockAdditional of each frame is
    /// a second stream whose luma is the alpha), as FFmpeg's libvpx wrappers do. The pictures
    /// then carry [`Planes::a`]. On the CPU only.
    pub alpha: bool,
    /// What the consumer of `decode_until` reads of the pictures: bit 0 luma, bit 1 chroma
    /// (3, both, unless the caller says otherwise; see [`super::codec::Decoder::reads`]).
    pub reads: std::sync::atomic::AtomicU8,
    /// The consumer handles high bit depth planes ([`Planes::hi`]): a decoder's 10-bit
    /// pictures reach `map` as they are instead of converted to 8 bits first.
    pub hi_ok: bool,
    /// Hardware decoders hand high bit depth pictures on as their samples too, not rounded to
    /// 8 bits (the CPU decoders always do): for a consumer that reads the samples themselves
    /// (the scene score, as FFmpeg's select computes it on 10-bit pictures). Needs `hi_ok`.
    pub hi_hw: bool,
    /// Optional smaller queue for mapped frames waiting behind the current decode job.
    pub(crate) mapped_buffer: Option<usize>,
    /// Hold the consumer's own run to the queue budget as well (frames carrying their native
    /// samples, `--repeat-details`). Off by default.
    pub(crate) strict_queue: bool,
    /// Sample index -> display index (`None`: hidden by the edit list).
    sample_disp: Vec<Option<usize>>,
    /// Where decoding can start, ascending: key frames a fresh decoder can start on without
    /// losing pictures (H.264 IDR, HEVC IDR/BLA and CRA without RASL pictures, VP8/VP9/AV1
    /// key frames). An open-GOP H.264 key frame is not one: OpenH264 drops the B-frames after it.
    syncs: Vec<usize>,
    /// HEVC CRA pictures with RASL pictures (open GOPs), entries of `syncs` too: decoding may
    /// start there, but the leading pictures that follow such a CRA in decoding order (shown
    /// before it) come from the previous entry point. CRA sample -> end of its leading
    /// samples. A long open-GOP stream (x265's default) is otherwise one GOP per IDR, and the
    /// runs of a scan wait for the longest one. CPU decoding only (see [`Video::plan`]).
    soft: BTreeMap<usize, usize>,
    /// AV1 sequence header facts for [`codec::av1_is_reference`].
    av1: Option<codec::Av1HdrInfo>,
}

/// Whether a VP8 or VP9 frame is a key frame (its uncompressed header), for the alpha stream.
fn vpx_key(codec: Codec, d: &[u8]) -> bool {
    match codec {
        Codec::Vp8 => d.first().is_some_and(|b| b & 1 == 0),
        Codec::Vp9 => {
            // frame_marker(2) profile_low(1) profile_high(1) [reserved(1) if profile 3]
            // show_existing_frame(1) frame_type(1): 0 is a key frame.
            let Some(&b) = d.first() else { return false };
            if b >> 6 != 2 {
                return false;
            }
            let profile = ((b >> 5) & 1) | (((b >> 4) & 1) << 1);
            let bit = if profile == 3 { 3 } else { 2 };
            let show_existing = (b >> (3 - (bit - 2))) & 1;
            let frame_type = (b >> (2 - (bit - 2))) & 1;
            show_existing == 0 && frame_type == 0
        }
        _ => false,
    }
}

impl Video {
    /// Decode the alpha channel too ([`Video::alpha`]). Decoding may then only start where the
    /// alpha stream has a key frame as well (libvpx places its own key frames in each stream).
    pub fn set_alpha(&mut self, on: bool) {
        self.alpha = on;
        if !on || self.track().adds.is_empty() {
            return;
        }
        let t = self.track();
        let keep: Vec<usize> = self
            .syncs
            .iter()
            .copied()
            .filter(|&s| {
                let (o, n) = t.adds.get(s).copied().unwrap_or((0, 0));
                s == 0
                    || (n > 0
                        && self.mp4.read_sample(&super::mp4::Sample { offset: o, size: n.min(16), ..t.samples[s] }).is_ok_and(|d| vpx_key(self.codec, &d)))
            })
            .collect();
        self.syncs = if keep.is_empty() { vec![0] } else { keep };
    }

    pub fn open(path: &Path) -> Result<Video> {
        let mp4 = Mp4::open(path)?;
        let track =
            mp4.tracks.iter().position(|t| t.kind == Kind::Video && !t.samples.is_empty()).ok_or_else(|| anyhow!("{} has no video stream", path.display()))?;
        let t = &mp4.tracks[track];
        let Some(codec) = Codec::of(t.codec()) else {
            return Err(Unsupported { what: "video", detected: t.codec().to_string(), path: path.to_path_buf() }.into());
        };
        let info = codec::probe(&mp4, t, codec)?;
        let pres = presentation(t, mp4.movie_timescale);
        let mut order: Vec<(f64, usize)> = pres.iter().enumerate().filter_map(|(i, p)| p.map(|p| (p, i))).collect();
        if order.is_empty() {
            bail!("{} has no decodable video packets", path.display());
        }
        order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut sample_disp = vec![None; t.samples.len()];
        for (d, &(_, s)) in order.iter().enumerate() {
            sample_disp[s] = Some(d);
        }
        let mut syncs = vec![];
        let mut soft = BTreeMap::new();
        for i in (0..t.samples.len()).filter(|&i| t.samples[i].sync) {
            if codec::is_entry(&mp4, t, codec, info.nal_len, i) {
                syncs.push(i);
            } else if codec == Codec::Hevc && codec::hevc_cra(&mp4, t, info.nal_len, i) {
                syncs.push(i);
                soft.insert(i, codec::hevc_leading_end(&mp4, t, info.nal_len, i));
            }
        }
        // AV1: what frame headers need from the sequence header (the one in av1C, else the
        // first sample's), to tell the frames nothing refers to.
        let av1 = (codec == Codec::Av1)
            .then(|| {
                let cfg = t.entry().config.get(4..).unwrap_or(&[]).to_vec();
                let first = t.samples.first().and_then(|s| mp4.read_sample(s).ok()).unwrap_or_default();
                [cfg, first].iter().find_map(|d| codec::av1_obus(d).iter().find(|o| o.0 == 1).and_then(|o| codec::av1_hdr_info(&d[o.1..o.3])))
            })
            .flatten();
        let (mut width, mut height) = (info.width, info.height);
        if t.rotation == 90 || t.rotation == 270 {
            std::mem::swap(&mut width, &mut height);
        }
        Ok(Video {
            disp: order.iter().map(|o| o.1).collect(),
            pts: order.iter().map(|o| o.0).collect(),
            key: order.iter().map(|o| t.samples[o.1].sync).collect(),
            rotation: t.rotation,
            mirror: t.mirror,
            hw_out: None,
            hwaccel: super::hwdec::Request::from_env(),
            alpha: false,
            reads: std::sync::atomic::AtomicU8::new(3),
            hi_ok: false,
            strict_queue: false,
            hi_hw: false,
            mapped_buffer: None,
            width,
            height,
            codec,
            info,
            sample_disp,
            syncs: if syncs.is_empty() { vec![0] } else { syncs },
            soft,
            track,
            mp4,
            av1,
        })
    }

    pub fn track(&self) -> &super::mp4::Track {
        &self.mp4.tracks[self.track]
    }

    fn open_decoder(&self, config: &[u8], nal_len: usize, threads: usize) -> Result<Box<dyn codec::Decoder>> {
        if self.codec == Codec::Ffv1 {
            codec::open_ffv1(&self.info, config)
        } else {
            codec::open(self.codec, config, nal_len, threads)
        }
    }

    /// The "user data unregistered" SEI messages (UUID, payload) of display frame `d`, as
    /// FFmpeg attaches them to the frame. Only H.264 and HEVC carry them.
    pub fn sei_unregistered(&self, d: usize) -> Vec<([u8; 16], Vec<u8>)> {
        if !matches!(self.codec, Codec::H264 | Codec::Hevc) {
            return vec![];
        }
        match self.mp4.read_sample(&self.track().samples[self.disp[d]]) {
            Ok(data) => sei_unregistered(self.codec, &data, self.info.nal_len),
            Err(_) => vec![],
        }
    }

    /// What one decoder run of this stream holds in memory, roughly, with `inner` threads:
    /// its reference and in-flight pictures at the coded size (measured: libavc ~22 1080p
    /// pictures, libvpx 6 to 8 4K pictures; the AV1 worker 16-bit pictures for its 8
    /// reference slots, its frame threads and the 8 slots of its shared-memory ring).
    fn run_bytes(&self, inner: usize) -> usize {
        let px = self.info.width as usize * self.info.height as usize;
        let chroma = match self.info.chroma {
            3 => 3.0,
            2 => 2.0,
            0 => 1.0,
            _ => 1.5,
        };
        let sample = if self.info.bit_depth > 8 { 2.0 } else { 1.0 };
        let pictures = match self.codec {
            Codec::H264 => 20 + 2 * inner,
            Codec::Hevc => 20 + inner,
            // Frame threads: a frame in flight per thread, the 3 reference slots, the output.
            Codec::Vp8 => 6 + if inner > 1 && codec::vp8_frame_threads() { inner } else { 0 },
            Codec::Vp9 => 8 + inner,
            Codec::Av1 => 16 + inner,
            // The lossless decoder keeps signed samples for slice reconstruction and assembly.
            Codec::Ffv1 => 8,
        };
        (px as f64 * chroma * sample) as usize * pictures
    }

    pub fn frames(&self) -> usize {
        self.disp.len()
    }

    /// What decoding `want` reads: the compressed bytes and the pictures of the sample ranges
    /// a single pass decodes (for the hardware decoding threshold).
    pub fn work(&self, want: &[usize]) -> super::hwdec::Work {
        if want.is_empty() {
            return Default::default();
        }
        let (plan, _, _) = self.plan(want, 1, usize::MAX, false, false);
        let samples = &self.track().samples;
        let mut w = super::hwdec::Work::default();
        for &(a, b) in &plan.segs {
            w.bytes += samples[a..b].iter().map(|s| s.size as u64).sum::<u64>();
            w.pixels += (b - a) as u64 * self.info.width as u64 * self.info.height as u64;
        }
        w.scattered = plan.segs.len() > 1 && plan.segs.iter().all(|&(a, b)| b - a == 1);
        w
    }

    /// Decoder runs that together output every wanted frame, in display order: each one
    /// decodes its sample ranges, every range from an entry point, and outputs the wanted frames
    /// whose display index is in `lo..=hi`. An edit list may show the media in another order
    /// than it is stored (a later GOP first, the second half of a GOP before its first half, a
    /// GOP backwards), so a run only streams while the decoder's output order (GOP by GOP in
    /// decoding order, then by composition time) matches the display order. A frame of a GOP
    /// that no run has touched starts a new run, which costs nothing. A frame of a GOP that was
    /// already started joins the current run, which then decodes each of its GOPs once and holds
    /// the frames back until they are due, while it has no more than `hold` frames; past that a
    /// new run decodes the GOP again. All runs together may read `REDECODE_LIMIT` times the
    /// samples of a single pass, so the work stays linear whatever the edit list looks like.
    ///
    /// A run that holds its frames normally ends at the first frame of a GOP no run has
    /// touched (that GOP can stream). On a montage that keeps coming back to one long GOP
    /// between short inserts, that rule decodes the long GOP once per return. So when the
    /// plan would pass the limit, it is made again with holding runs that also take the GOPs
    /// they meet for the first time, while they have no more than `hold` frames: everything
    /// that fits in the hold allowance is then decoded once. Only a plan that still passes
    /// the limit is refused.
    fn jobs(&self, want: &[usize], target_jobs: usize, hold: usize, soft: bool) -> Result<Plan> {
        let (mut plan, mut work, total) = self.plan(want, target_jobs, hold, false, soft);
        let limit = total.saturating_mul(REDECODE_LIMIT);
        if work > limit {
            (plan, work, _) = self.plan(want, target_jobs, hold, true, soft);
        }
        if work > limit {
            bail!(
                "the edit list shows the frames out of decoding order in a way that needs {work} sample decodes for {} frames: more than the limit of {limit} ({REDECODE_LIMIT} times the {total} of a single pass)",
                want.len()
            );
        }
        Ok(plan)
    }

    /// One plan for [`Video::jobs`], with the samples it decodes and those of a single pass.
    /// `greedy`: a run that holds its frames also takes GOPs no run has touched.
    /// `soft`: runs may start at open-GOP CRA pictures (`Video::soft`; the CPU decoders only:
    /// NVDEC started at such a CRA loses a later picture).
    fn plan(&self, want: &[usize], target_jobs: usize, hold: usize, greedy: bool, soft: bool) -> (Plan, usize, usize) {
        let hard: Vec<usize>;
        let syncs: &[usize] = if soft || self.soft.is_empty() {
            &self.syncs
        } else {
            hard = self.syncs.iter().copied().filter(|s| !self.soft.contains_key(s)).collect();
            &hard
        };
        // The entry point a sample decodes from: the last one at or before it, except for the
        // leading pictures of an open-GOP CRA (`soft`), which need the one before.
        let gop = |s: usize| {
            let g = syncs.partition_point(|&k| k <= s).saturating_sub(1);
            match self.soft.get(&syncs[g]) {
                Some(&end) if g > 0 && s > syncs[g] && s < end => g - 1,
                _ => g,
            }
        };
        // For every GOP that holds a wanted frame: the last wanted sample (sets the run size).
        let mut gops: BTreeMap<usize, usize> = BTreeMap::new();
        for &d in want {
            let s = self.disp[d];
            let e = gops.entry(gop(s)).or_insert(s);
            *e = (*e).max(s);
        }
        let total: usize = gops.iter().map(|(g, last)| last + 1 - syncs[*g].min(*last)).sum();
        let per = (total / target_jobs.max(1)).max(1);
        let samples = &self.track().samples;
        // The run being built: its sample ranges (start -> end), and the GOP and the sample of
        // its last frame.
        struct Run {
            segs: BTreeMap<usize, usize>,
            job: Job,
            last_g: usize,
            last_s: usize,
        }
        let mut plan = Plan { jobs: vec![], segs: vec![] };
        let mut work = 0usize;
        let mut close = |run: Run, plan: &mut Plan| {
            let at = plan.segs.len();
            plan.segs.extend(run.segs);
            work += plan.segs[at..].iter().map(|(a, b)| b - a).sum::<usize>();
            plan.jobs.push(Job { segs: (at, plan.segs.len()), ..run.job });
        };
        // The GOPs some run decodes already.
        let mut started = vec![false; syncs.len()];
        let mut cur: Option<Run> = None;
        for &d in want {
            let s = self.disp[d];
            let g = gop(s);
            let start = syncs[g].min(s);
            let again = std::mem::replace(&mut started[g], true);
            if let Some(run) = cur.as_mut() {
                let mut join = false;
                if !run.job.held {
                    let (a, b) = run.segs.iter().next().map(|(a, b)| (*a, *b)).unwrap_or((start, start));
                    // The same GOP, later in composition order: the decoder outputs it after the last one.
                    let same = g == run.last_g && samples[s].cts > samples[run.last_s].cts;
                    // The next GOP in decoding order: the same decoder continues while the run is small.
                    // (After an open-GOP CRA's leading pictures the run already decodes past it.)
                    let next = g > run.last_g && b >= start && b - a < per;
                    join = same || next;
                }
                if !join && (again || (greedy && run.job.held)) && run.job.frames < hold {
                    run.job.held = true;
                    join = true;
                }
                if join {
                    // The range that holds this GOP (or ends where it starts) grows; otherwise
                    // the GOP is a range of its own.
                    match run.segs.range_mut(..=start).next_back() {
                        Some((_, b)) if *b >= start => *b = (*b).max(s + 1),
                        _ => {
                            run.segs.insert(start, s + 1);
                        }
                    }
                    run.job.hi = d;
                    run.job.frames += 1;
                    (run.last_g, run.last_s) = (g, s);
                    continue;
                }
            }
            if let Some(run) = cur.take() {
                close(run, &mut plan);
            }
            cur = Some(Run { segs: BTreeMap::from([(start, s + 1)]), job: Job { segs: (0, 0), lo: d, hi: d, frames: 1, held: false }, last_g: g, last_s: s });
        }
        if let Some(run) = cur {
            close(run, &mut plan);
        }
        (plan, work, total)
    }

    /// Decode the frames `want` (display indices, ascending), map each one on a worker thread
    /// and hand the results to `consume` in display order. Returns how many were delivered.
    pub fn decode<T: Send>(
        &self,
        want: &[usize],
        frame_bytes: usize,
        map: impl Fn(usize, &Planes) -> T + Sync,
        mut consume: impl FnMut(usize, T),
    ) -> Result<usize> {
        self.decode_until(want, frame_bytes, map, |d, t| {
            consume(d, t);
            true
        })
    }

    /// [`Video::decode`] where `consume` returns false to stop: no more frames are delivered
    /// and the decoders stop at their next sample.
    pub fn decode_until<T: Send>(
        &self,
        want: &[usize],
        frame_bytes: usize,
        map: impl Fn(usize, &Planes) -> T + Sync,
        consume: impl FnMut(usize, T) -> bool,
    ) -> Result<usize> {
        self.decode_tapped(want, frame_bytes, |d, p, _| map(d, p), consume)
    }

    /// [`Video::decode_until`] whose `map` also sees the decoder's own picture, before any
    /// conversion ([`NativeView`]): for a consumer that compares decoded samples exactly.
    pub fn decode_tapped<T: Send>(
        &self,
        want: &[usize],
        frame_bytes: usize,
        map: impl Fn(usize, &Planes, &NativeView) -> T + Sync,
        mut consume: impl FnMut(usize, T) -> bool,
    ) -> Result<usize> {
        if want.is_empty() {
            return Ok(0);
        }
        let threads = decode_threads();
        let alpha_on = self.alpha && !self.track().adds.is_empty();
        // Nothing reads the pictures (a plain decode to a null output, `reads` 0): the GPU
        // would only read them back.
        let blind = self.reads.load(Ordering::Relaxed) == 0;
        let hw = if alpha_on { None } else { super::hwdec::select(self.codec, &self.info, &self.hwaccel, super::hwdec::Work { blind, ..self.work(want) }) };
        // A hardware decoder runs a few instances at once: they share one engine and video memory.
        let cpu_threads = threads;
        let threads = if hw.is_some() { super::hwdec::parallel() } else { threads };
        // The size a hardware decoder scales to, in coded orientation (even).
        let hw_out =
            self.hw_out.map(|(w, h)| if self.rotation == 90 || self.rotation == 270 { (h, w) } else { (w, h) }).map(|(w, h)| (w.max(2) & !1, h.max(2) & !1));
        let frame_bytes = frame_bytes.max(1);
        let Plan { jobs, segs } = self.jobs(want, threads * 3, (HOLD_BYTES / frame_bytes).max(1), hw.is_none())?;
        let wanted: std::collections::HashSet<usize> = if want.len() == self.frames() { Default::default() } else { want.iter().copied().collect() };
        let all = want.len() == self.frames();
        let config = self.track().entry().config.clone();
        let nal_len = self.info.nal_len;
        // With fewer jobs than cores (few entry points), each decoder may use threads itself.
        // Decoders that thread internally (libvpx, vp9-mt, rav1d) get twice their share: GOPs
        // are uneven, so the cores of the short ones would idle (a 6 s 4K VP9 cut with five
        // GOPs decodes 1.6x faster with 4 threads per GOP than with 1).
        // When the runs alone (nearly) fill the cores, one thread each: libavc and libhevc wait
        // for each other's rows by spinning, which only costs CPU then (a 4K H.264 scan with
        // 15 GOPs on 16 cores: 4.3 s with one thread per GOP, 5.1 s with three).
        let inner_for = |runs: usize| if runs * 10 >= threads * 9 { 1 } else { (threads * 2).div_ceil(runs.max(1)).clamp(1, 8) };
        let inner_env: Option<usize> = std::env::var("RETINA_INNER").ok().and_then(|v| v.parse().ok());
        let mut inner = inner_env.unwrap_or(inner_for(jobs.len()));
        // Memory: `budget` bounds the decoded frames waiting for the consumer; the decoders
        // themselves are bounded by how many runs decode at once (one worker thread each).
        let budget = memory_budget(cpu_threads);
        let mut runs = threads.min(jobs.len()).max(1);
        if hw.is_none() {
            // Decoders scale differently inside: libavc spins past 2 threads (a 30 s long-GOP 4K
            // H.264 scan on 8 threads: 13 s with 8 runs of 1 thread, 17 s with 4 of 2, 32 s with
            // 2 of 4), libvpx's VP8 does not thread, VP9 and AV1 go up to 8. libhevc waits on
            // condition variables (`retina_hevc_mt.c`) and goes up to 4; every run holds ~21
            // pictures whatever its threads, so fewer, wider runs keep a 4K HEVC scan near
            // FFmpeg's memory (60 s scdet at 8 threads, load 30: 4 runs of 2 1.20 GB and 9.6 s,
            // 2 of 4 0.68 GB and 8.8 s; FFmpeg 0.46 GB).
            let max_inner = match self.codec {
                Codec::H264 => 2,
                Codec::Hevc => 4,
                Codec::Vp8 => 1,
                Codec::Vp9 => 8,
                Codec::Av1 => 16,
                Codec::Ffv1 => 1,
            };
            // The runs' decoders may hold about as much as the frames (the budget), but there
            // are always enough runs to keep the threads busy; fewer runs get the threads the
            // others would have used. Every job at once: the inner threads as with all jobs
            // (the decoders' memory hardly depends on them, and libavc with 4 per run scanned a
            // 4-GOP 4K clip in 13.5 s against 16.9 s with 2). Capped or not (all cores), the
            // same rule: FFmpeg-like memory by default.
            let inner_of = |r: usize| inner_env.unwrap_or(if r >= jobs.len() { inner_for(jobs.len()) } else { threads.div_ceil(r).clamp(1, max_inner) });
            let min_runs = if self.codec == Codec::Ffv1 { 1 } else { threads.div_ceil(max_inner).min(runs) };
            while runs > min_runs && runs * self.run_bytes(inner_of(runs)) > budget {
                runs -= 1;
            }
            inner = inner_of(runs);
        }
        // H.264 with frame threads scales inside one GOP (a 30 s long-GOP 4K decode on 8
        // threads: 8.8 s with one run of 8, 12.5 s with 2 of 4, 22 s with 4 of 2), and every run
        // holds its own pictures: few runs, the threads inside them. A full decode takes one run;
        // sampled frames (short ranges from many entry points) a few, at least 4 threads each.
        // VP8 with frame threads (third_party/vp8ft) likewise.
        // HEVC over libhevc likewise when the GOP runs would wait for each other: when each run
        // after the first can buffer less than a quarter of its GOP's frames, it stops with its
        // buffer full until the consumer reaches it, and the runs take turns (a 60 s 4K decode,
        // 8 threads, 12 MB frames, room for 3 of 360 frames per run: 8.0 s with one run of 8,
        // 9.8 s with 2 of 4, 13.9 s with 4 of 2, 31 s with 8 of 1). Small frames (a scan's
        // scaled pictures: room for half a GOP per run) keep the GOPs side by side, which is
        // faster there (60 s 4K scale+scdet: 32 s with 4 runs of 2, 62 s with one of 8).
        let gop_bytes = (want.len() / jobs.len().max(1)).max(1).saturating_mul(frame_bytes);
        let runs_wait = gop_bytes.saturating_mul(runs.saturating_sub(1)) > budget.saturating_mul(4);
        let frame_threads = match self.codec {
            Codec::H264 => codec::avc_frame_threads(&config),
            Codec::Hevc => codec::hevc_frame_threads(&config) && runs_wait,
            Codec::Vp8 => codec::vp8_frame_threads(),
            _ => false,
        };
        if hw.is_none() && inner_env.is_none() && frame_threads && threads > 1 {
            runs = if all { 1 } else { jobs.len().min(threads / 4).max(1) };
            while runs > 1 && runs * self.run_bytes(threads / runs) > budget {
                runs -= 1;
            }
            inner = (threads / runs).max(1);
        }
        if let Some(r) = std::env::var("RETINA_RUNS").ok().and_then(|v| v.parse::<usize>().ok()) {
            runs = r.clamp(1, jobs.len().max(1));
        }
        // One run takes the jobs one after another. A decoder that threads inside a GOP (AV1,
        // VP8 with frame threads, HEVC, H.264 with frame threads) then goes on through the key
        // frames, as FFmpeg's does, instead of draining and refilling its threads (and, for AV1,
        // starting a worker process) at every GOP: the contiguous ranges become one. A key frame
        // these ranges start at resets everything the decoder carries, so the pictures are the
        // same. (A 6 s 4K H.264 clip with three GOPs, 8 threads: 1.15 s against 1.35 s.)
        let continuous = match self.codec {
            Codec::Av1 => true,
            Codec::Vp8 => codec::vp8_frame_threads() && inner > 1,
            Codec::Hevc | Codec::H264 => frame_threads && inner > 1,
            _ => false,
        };
        // Only when the jobs (in display order) read the samples in stored order too: an edit
        // list that shows a later stored GOP first would come out of one decoder in stored
        // order, and the frames the job waits for would be given up as lost.
        // (Ranges may overlap where a run takes an open-GOP CRA's leading pictures and the next
        // one starts at the CRA: one decoder then simply goes on.)
        let stored_order = jobs
            .iter()
            .flat_map(|j| segs[j.segs.0..j.segs.1].iter())
            .collect::<Vec<_>>()
            .windows(2)
            .all(|w| w[0].1 <= w[1].0 || (w[0].0 <= w[1].0 && w[0].1 <= w[1].1));
        let (jobs, segs) = if runs == 1 && hw.is_none() && !alpha_on && continuous && stored_order && jobs.len() > 1 && jobs.iter().all(|j| !j.held) {
            merge_jobs(&jobs, &segs)
        } else {
            (jobs, segs)
        };
        // A range a hardware decoder hands back decodes on the CPU with the cores the hardware
        // runs leave free.
        let t0 = std::time::Instant::now();
        let fallback_inner = if hw.is_some() { (cpu_threads / threads.max(1)).clamp(1, 8) } else { inner };
        if std::env::var_os("RETINA_TIMING").is_some() {
            eprintln!(
                "[plan] {:?} {} frames, {} jobs {:?}, {} runs x {} inner, frame threads {}, hw {:?}, {} B/frame, threads {}, merged {}",
                self.codec,
                want.len(),
                jobs.len(),
                jobs.iter().map(|j| j.frames).collect::<Vec<_>>(),
                runs,
                inner,
                frame_threads,
                hw,
                frame_bytes,
                cpu_threads,
                jobs.len() == 1 && segs.len() == 1
            );
        }
        let (cw, chh) = (self.info.width as usize, self.info.height as usize);
        // Results in flight are bounded by memory: about 1.5 GB of mapped frames at most.
        // A run that holds its frames back counts with all of them.
        let held = jobs.iter().filter(|j| j.held).map(|j| j.frames).max().unwrap_or(0);
        let per_job = (want.len() / jobs.len().max(1)).max(held).max(1).saturating_mul(frame_bytes);
        // Runs that stream their frames are bounded by the frames waiting for the consumer
        // instead (below): every core can work on a GOP of its own, and a run blocks only when
        // its frames would push the buffer past the budget while an earlier run is consumed.
        let in_flight = if held > 0 { (budget.min(1_500_000_000) / per_job).clamp(2, threads * 2) } else { threads * 2 };
        let queue_budget = self.mapped_buffer.map_or(budget, |limit| limit.min(budget));
        // Bytes of decoded frames waiting for the consumer.
        let used = AtomicUsize::new(0);

        let next = AtomicUsize::new(0);
        let abort = AtomicBool::new(false);
        // Per job: frames delivered so far and the outcome once it is finished. Frames stream
        // to the consumer while their job is still decoding.
        struct Slot<T> {
            items: VecDeque<(usize, T)>,
            done: Option<Result<()>>,
        }
        let slots: Mutex<(Vec<Slot<T>>, usize)> = Mutex::new(((0..jobs.len()).map(|_| Slot { items: VecDeque::new(), done: None }).collect(), 0));
        let ready = Condvar::new();
        let mut delivered = 0usize;
        let mut last: Option<usize> = None;
        let mut first_err: Option<anyhow::Error> = None;
        std::thread::scope(|sc| {
            for _ in 0..runs {
                sc.spawn(|| {
                    // A decoder that can start another range is kept for the run's next range.
                    let mut cached: Option<Box<dyn codec::Decoder>> = None;
                    loop {
                        let j = next.fetch_add(1, Ordering::SeqCst);
                        if j >= jobs.len() || abort.load(Ordering::SeqCst) {
                            break;
                        }
                        // Wait until the consumer is close enough.
                        {
                            let mut g = slots.lock().unwrap();
                            while j >= g.1 + in_flight && !abort.load(Ordering::SeqCst) {
                                g = ready.wait(g).unwrap();
                            }
                        }
                        let Job { segs: (seg_lo, seg_hi), lo, hi, held, .. } = jobs[j];
                        let t_job = std::time::Instant::now();
                        let segs = &segs[seg_lo..seg_hi];
                        let in_job = |d: &usize| (lo..=hi).contains(d) && (all || wanted.contains(d));
                        let res = (|| -> Result<()> {
                            // Pictures leave the job in display order, whatever order the decoder
                            // gives them in (HEVC comes out in decoding order).
                            let mut expect: Vec<usize> = segs.iter().flat_map(|&(a, b)| a..b).filter_map(|s| self.sample_disp[s]).filter(in_job).collect();
                            expect.sort_unstable();
                            let expect: VecDeque<usize> = expect.into();
                            // Pictures not yet released and the display order still expected; a
                            // decoder with a parallel sink fills them from its own threads.
                            let st: Mutex<(BTreeMap<usize, T>, VecDeque<usize>)> = Mutex::new((BTreeMap::new(), expect));
                            let release = |pending: &mut BTreeMap<usize, T>, expect: &mut VecDeque<usize>, end: bool| {
                                let mut out = vec![];
                                loop {
                                    match expect.front() {
                                        Some(f) if pending.contains_key(f) => {
                                            let f = expect.pop_front().unwrap();
                                            out.push((f, pending.remove(&f).unwrap()));
                                        }
                                        // A picture the decoder lost does not hold the others back for long
                                        // (in a run that holds its frames back: until its end).
                                        // (pictures of a frame-threaded decoder may come a few out of order)
                                        Some(_) if end || (!held && pending.len() > 16 + 2 * inner) => {
                                            expect.pop_front();
                                        }
                                        _ => break,
                                    }
                                }
                                if end {
                                    out.extend(std::mem::take(pending));
                                }
                                if !out.is_empty() {
                                    let mut g = slots.lock().unwrap();
                                    used.fetch_add(out.len() * frame_bytes, Ordering::SeqCst);
                                    g.0[j].items.extend(out);
                                    ready.notify_all();
                                    // Wait while the buffer is over budget, unless the consumer is
                                    // on this run (it must always progress). With a strict queue the
                                    // consumer's run waits too, while its own frames are there for
                                    // the consumer to take (taking them empties the slot and wakes it).
                                    while (j != g.1 || (self.strict_queue && !g.0[j].items.is_empty()))
                                        && used.load(Ordering::SeqCst) > queue_budget
                                        && !abort.load(Ordering::SeqCst)
                                    {
                                        g = ready.wait(g).unwrap();
                                    }
                                }
                            };
                            let samples = &self.track().samples;
                            // Every range has its own decoder: it starts at an entry point.
                            'segs: for &(start, end) in segs {
                                let hwd = hw.and_then(|b| super::hwdec::open(b, self.codec, &self.info, &config, &self.hwaccel, hw_out));
                                // One picture of the range (with its alpha plane, if any): mapped,
                                // then released in display order. Callable from several threads.
                                let process = |p: super::h264::Picture<'_>, alpha: Option<Vec<u8>>| {
                                    let s = p.tag as usize;
                                    if s < start || s >= end {
                                        return;
                                    }
                                    let Some(d) = self.sample_disp[s] else { return };
                                    // Not (or no longer) expected: a picture decoded again after a
                                    // hardware decoder handed its range to the CPU.
                                    if !in_job(&d) || st.lock().unwrap().1.binary_search(&d).is_err() {
                                        return;
                                    }
                                    // A stream with alpha whose frame has none: opaque, as libvpx-vp9 in FFmpeg.
                                    let opaque;
                                    let a = match (&alpha, alpha_on) {
                                        (Some(a), _) => Some(a.as_slice()),
                                        (None, true) => {
                                            opaque = vec![255u8; p.sy * p.h];
                                            Some(opaque.as_slice())
                                        }
                                        (None, false) => None,
                                    };
                                    let planes = Planes { w: p.w, h: p.h, y: p.y, u: p.u, v: p.v, sy: p.sy, suv: p.suv, a, hi: p.hi };
                                    // The picture as the decoder made it, and whether that is the
                                    // stream's own sample layout (see `NativeView::derived`).
                                    let native = NativeView {
                                        planes,
                                        derived: if hw.is_some() {
                                            Some("hardware_decoder")
                                        } else if self.info.chroma != 1 {
                                            Some("chroma_converted_to_420")
                                        } else if self.info.bit_depth > 8 && p.hi.is_none() {
                                            Some("bit_depth_reduced")
                                        } else if !alpha_on && !self.track().adds.is_empty() {
                                            Some("alpha_not_decoded")
                                        } else {
                                            None
                                        },
                                        full_range: self.info.full_range,
                                        matrix: self.info.matrix,
                                        bit_depth: self.info.bit_depth,
                                    };
                                    // A high bit depth picture goes on as it is only to a consumer
                                    // that reads it, and only when nothing below transforms it.
                                    let mut eight = None;
                                    let planes = if planes.hi.is_some()
                                        && (!self.hi_ok || a.is_some() || self.mirror || self.rotation != 0 || (p.w, p.h) != (cw, chh))
                                    {
                                        planes.eight(&mut eight)
                                    } else {
                                        planes
                                    };
                                    // A picture of another size (a stream that changes resolution) is
                                    // scaled to the size the stream declares, as FFmpeg's automatic
                                    // scale does it (bicubic swscale) when the picture is 8-bit 4:2:0.
                                    let resized;
                                    let planes = if (p.w, p.h) != (cw, chh) && hw_out != Some((p.w as u32, p.h as u32)) {
                                        let exact = if planes.hi.is_none() {
                                            crate::ff::scaler_cr::plan(p.w, p.h, cw, chh, crate::ff::scaler_cr::Algo::Bicubic, false)
                                        } else {
                                            None
                                        };
                                        resized = match exact {
                                            Some(plan) => crate::ff::scaler_cr::scale_planes(&planes, &plan),
                                            None => super::frame::resize_yuv(&planes, cw, chh),
                                        };
                                        resized.planes()
                                    } else {
                                        planes
                                    };
                                    let t = if self.mirror {
                                        let y = Yuv::from_planes(&planes).hflip();
                                        map(d, &y.rotate(self.rotation).planes(), &native)
                                    } else if self.rotation != 0 {
                                        map(d, &Yuv::rotated_from_planes(&planes, self.rotation).planes(), &native)
                                    } else {
                                        map(d, &planes, &native)
                                    };
                                    let mut g = st.lock().unwrap();
                                    let (pending, expect) = &mut *g;
                                    pending.insert(d, t);
                                    release(pending, expect, false);
                                };
                                // On the decoder's threads, which already map several pictures at
                                // once: no nested row parallelism.
                                let sink = |p: super::h264::Picture<'_>| crate::ff::scale::serially(|| process(p, None));
                                let mut on_hw = hwd.is_some();
                                let mut dec = match hwd {
                                    Some(d) => d,
                                    None => match cached.take() {
                                        Some(d) => d,
                                        None => self.open_decoder(&config, nal_len, inner)?,
                                    },
                                };
                                if !on_hw && !alpha_on {
                                    let r = self.reads.load(Ordering::Relaxed);
                                    dec.reads(r & 1 != 0, r & 2 != 0);
                                }
                                if on_hw {
                                    dec.high(self.hi_ok && self.hi_hw);
                                    // Only the wanted pictures are copied back from the GPU.
                                    dec.only(if all {
                                        None
                                    } else {
                                        Some((start..end).filter(|&s| self.sample_disp[s].is_some_and(|d| in_job(&d))).map(|s| s as u64).collect())
                                    });
                                }
                                // The alpha stream's pictures by tag, until their colour picture comes.
                                let alpha_pics: std::cell::RefCell<std::collections::HashMap<u64, (Vec<u8>, usize, usize)>> = Default::default();
                                let mut adec = if alpha_on { Some(codec::open(self.codec, &config, nal_len, inner)?) } else { None };
                                let mut on_pic = |p: super::h264::Picture<'_>| {
                                    // Its alpha, repacked to the colour picture's luma stride.
                                    let alpha = alpha_pics.borrow_mut().remove(&p.tag).filter(|a| (a.1, a.2) == (p.w, p.h)).map(|(a, aw, ah)| {
                                        let mut o = vec![0u8; p.sy * ah];
                                        for r in 0..ah {
                                            o[r * p.sy..r * p.sy + aw].copy_from_slice(&a[r * aw..r * aw + aw]);
                                        }
                                        o
                                    });
                                    process(p, alpha);
                                };
                                // A frame-threaded decoder maps its pictures on its own threads.
                                let par = !on_hw && !alpha_on && dec.parallel(Some(&sink));
                                // Once more on the CPU when a hardware decoder fails at the end of the range.
                                'retry: loop {
                                    let mut panicked = false;
                                    let mut s = start;
                                    while s < end {
                                        // A truncated file ends the stream where its data ends.
                                        if samples[s].offset.saturating_add(samples[s].size as u64) > self.mp4.size {
                                            break;
                                        }
                                        let data = self.mp4.read_sample(&samples[s])?;
                                        // A picture nothing refers to is only decoded when it is wanted.
                                        let wanted = all || self.sample_disp[s].is_some_and(|d| in_job(&d));
                                        let needed = s == start
                                            || wanted
                                            || alpha_on
                                            || match &self.av1 {
                                                Some(a) => codec::av1_is_reference(&data, a),
                                                None => codec::is_reference(self.codec, &data, nal_len),
                                            };
                                        if !needed {
                                            s += 1;
                                            continue;
                                        }
                                        if !wanted {
                                            dec.will_discard(s as u64);
                                        }
                                        // A decoder that panics on damaged data ends its run here, like
                                        // the end of a truncated file: the frames after it are missing.
                                        if let Some(ad) = adec.as_mut() {
                                            let (ao, asz) = self.track().adds.get(s).copied().unwrap_or((0, 0));
                                            if asz > 0 && ao.saturating_add(asz as u64) <= self.mp4.size {
                                                let adata = self.mp4.read_sample(&super::mp4::Sample { offset: ao, size: asz, ..samples[s] })?;
                                                let mut keep = |ap: super::h264::Picture<'_>| {
                                                    let mut buf = vec![0u8; ap.w * ap.h];
                                                    for r in 0..ap.h {
                                                        buf[r * ap.w..(r + 1) * ap.w].copy_from_slice(&ap.y[r * ap.sy..r * ap.sy + ap.w]);
                                                    }
                                                    alpha_pics.borrow_mut().insert(ap.tag, (buf, ap.w, ap.h));
                                                };
                                                let _ = super::guard::catch(|| ad.decode(&adata, s as u64, samples[s].cts, s == start, &mut keep));
                                            }
                                        }
                                        let ok = super::guard::catch(|| dec.decode(&data, s as u64, samples[s].cts, s == start, &mut on_pic));
                                        // A hardware decoder that fails (no video memory, a stream the engine
                                        // refuses, a driver error) hands its range to the CPU, which decodes it
                                        // again from the entry point; pictures already delivered are skipped.
                                        if on_hw && !matches!(ok, Ok(Ok(()))) {
                                            super::hwdec::note(match &ok {
                                                Ok(Err(e)) => format!("fell back to the CPU: {e:#}"),
                                                Err(e) => format!("fell back to the CPU: the hardware decoder panicked: {e}"),
                                                Ok(Ok(())) => unreachable!(),
                                            });
                                            on_hw = false;
                                            dec = self.open_decoder(&config, nal_len, fallback_inner)?;
                                            s = start;
                                            continue;
                                        }
                                        s += 1;
                                        match ok {
                                            Ok(r) => r?,
                                            Err(_) => {
                                                panicked = true;
                                                break;
                                            }
                                        }
                                        if abort.load(Ordering::SeqCst) {
                                            break 'segs;
                                        }
                                    }
                                    if !panicked {
                                        let f = super::guard::catch(|| dec.flush(&mut on_pic));
                                        if on_hw && !matches!(f, Ok(Ok(()))) {
                                            super::hwdec::note(match &f {
                                                Ok(Err(e)) => format!("fell back to the CPU: {e:#}"),
                                                Err(e) => format!("fell back to the CPU: the hardware decoder panicked: {e}"),
                                                Ok(Ok(())) => unreachable!(),
                                            });
                                            on_hw = false;
                                            dec = self.open_decoder(&config, nal_len, fallback_inner)?;
                                            continue 'retry;
                                        }
                                    }
                                    if on_hw {
                                        if let Some(b) = hw {
                                            super::hwdec::mark_used(b);
                                        }
                                    } else if !panicked && dec.reusable() {
                                        if par {
                                            dec.parallel(None);
                                        }
                                        cached = Some(dec);
                                    }
                                    break;
                                }
                            }
                            {
                                let mut g = st.lock().unwrap();
                                let (pending, expect) = &mut *g;
                                release(pending, expect, true);
                            }
                            Ok(())
                        })();
                        if std::env::var_os("RETINA_TIMING").is_some() {
                            eprintln!(
                                "[job] {j} ({} frames) {:.3} s to {:.3} s",
                                jobs[j].frames,
                                t0.elapsed().as_secs_f64() - t_job.elapsed().as_secs_f64(),
                                t0.elapsed().as_secs_f64()
                            );
                        }
                        let failed = res.is_err();
                        slots.lock().unwrap().0[j].done = Some(res);
                        ready.notify_all();
                        if failed {
                            break;
                        }
                    }
                });
            }
            // Consumer: jobs in order, frames as they come.
            'jobs: for j in 0..jobs.len() {
                loop {
                    let (batch, done) = {
                        let mut g = slots.lock().unwrap();
                        while g.0[j].items.is_empty() && g.0[j].done.is_none() && !abort.load(Ordering::SeqCst) {
                            g = ready.wait(g).unwrap();
                        }
                        let slot = &mut g.0[j];
                        let batch = std::mem::take(&mut slot.items);
                        used.fetch_sub(batch.len() * frame_bytes, Ordering::SeqCst);
                        ready.notify_all();
                        (batch, slot.done.take())
                    };
                    for (d, t) in batch {
                        // Strictly ascending display order: a picture that turns up after a later
                        // one was delivered (the decoder lost it for a while) is dropped.
                        if last.is_some_and(|l| d <= l) {
                            continue;
                        }
                        last = Some(d);
                        delivered += 1;
                        if !consume(d, t) {
                            // Under the lock, so that no worker can miss the wakeup between
                            // reading `abort` and waiting.
                            {
                                let _g = slots.lock().unwrap();
                                abort.store(true, Ordering::SeqCst);
                            }
                            ready.notify_all();
                            break 'jobs;
                        }
                    }
                    match done {
                        Some(Ok(())) => break,
                        Some(Err(e)) => {
                            first_err = Some(e);
                            {
                                let _g = slots.lock().unwrap();
                                abort.store(true, Ordering::SeqCst);
                            }
                            ready.notify_all();
                            break 'jobs;
                        }
                        None if abort.load(Ordering::SeqCst) => break 'jobs,
                        None => {}
                    }
                }
                slots.lock().unwrap().1 = j + 1;
                ready.notify_all();
            }
        });
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(delivered)
    }
}

/// "User data unregistered" messages (payload type 5) of the prefix SEI NAL units of a sample.
pub fn sei_unregistered(codec: Codec, d: &[u8], nal_len: usize) -> Vec<([u8; 16], Vec<u8>)> {
    let mut out = vec![];
    let mut p = 0;
    while nal_len > 0 && p + nal_len < d.len() {
        let n = d[p..p + nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        let nal = &d[(p + nal_len).min(d.len())..(p + nal_len + n).min(d.len())];
        p += nal_len + n;
        let body = match codec {
            Codec::H264 if nal.first().is_some_and(|h| h & 31 == 6) => &nal[1..],
            Codec::Hevc if nal.len() >= 2 && (nal[0] >> 1) & 63 == 39 => &nal[2..],
            _ => continue,
        };
        // Emulation prevention: 00 00 03 -> 00 00.
        let mut rbsp = Vec::with_capacity(body.len());
        let mut zeros = 0;
        for &b in body {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            rbsp.push(b);
        }
        let mut q = 0;
        let read = |q: &mut usize| -> Option<usize> {
            let mut v = 0;
            loop {
                let b = *rbsp.get(*q)?;
                *q += 1;
                v += b as usize;
                if b != 0xff {
                    return Some(v);
                }
            }
        };
        // Messages until the RBSP trailing bits.
        while q + 1 < rbsp.len() {
            let (Some(kind), Some(size)) = (read(&mut q), read(&mut q)) else { break };
            let Some(payload) = rbsp.get(q..q + size) else { break };
            q += size;
            if kind == 5 && size >= 16 {
                out.push((payload[..16].try_into().unwrap(), payload[16..].to_vec()));
            }
        }
    }
    out
}

/// The jobs of one run as one job: its ranges in decoding order, those that touch merged.
fn merge_jobs(jobs: &[Job], segs: &[(usize, usize)]) -> (Vec<Job>, Vec<(usize, usize)>) {
    let mut out: Vec<(usize, usize)> = vec![];
    let mut all: Vec<(usize, usize)> = jobs.iter().flat_map(|j| segs[j.segs.0..j.segs.1].iter().copied()).collect();
    all.sort_unstable();
    for (a, b) in all {
        match out.last_mut() {
            Some(last) if last.1 >= a => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    let job = Job {
        segs: (0, out.len()),
        lo: jobs.iter().map(|j| j.lo).min().unwrap_or(0),
        hi: jobs.iter().map(|j| j.hi).max().unwrap_or(0),
        frames: jobs.iter().map(|j| j.frames).sum(),
        held: false,
    };
    (vec![job], out)
}

/// Decoder threads: `RETINA_THREADS`, else `-threads` ([`set_threads`]), else the cores (at most 16).
pub fn decode_threads() -> usize {
    std::env::var("RETINA_THREADS")
        .ok()
        .and_then(|t| t.parse().ok())
        .or_else(|| Some(THREADS.load(Ordering::Relaxed)).filter(|&n| n > 0))
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16))
        .max(1)
}

static THREADS: AtomicUsize = AtomicUsize::new(0);

/// `-threads N` (0: automatic, as in FFmpeg).
pub fn set_threads(n: usize) {
    THREADS.store(n, Ordering::Relaxed);
}

/// Bytes of decoded frames per decoder thread that may wait for the consumer (all cores
/// without `-threads N` / `RETINA_THREADS`); the decoders themselves are bounded by
/// how many runs decode at once (see [`Video::decode_until`]). With 16 MiB, 8 threads keep a
/// 4K AV1 decode at 0.64 GB (5.5 GB before; FFmpeg 0.57 GB); 32 MiB held 1.3 to 1.6 times
/// more on the H.264 and VP8 decodes for no measurable speed.
const BUDGET_PER_THREAD: usize = 16 << 20;

/// Bytes of decoded frames waiting for the consumer that one decode may hold:
/// [`BUDGET_PER_THREAD`] per decoder thread (all cores when uncapped), at least 128 MiB, at
/// most an eighth of the memory available. A quarter of the memory (1.5-8 GB) when uncapped
/// kept a 4K AV1 decode at 5.5 GB against FFmpeg's 0.66 GB; with frame threads and parallel
/// sinks the GOPs need no such buffer (4K, 16 threads: AV1 0.65 GB, VP8 0.41 GB, H.264
/// 0.72 GB; FFmpeg 0.66 / 0.30 / 0.54). `RETINA_BUFFER_MB` overrides it.
fn memory_budget(threads: usize) -> usize {
    if let Some(mb) = std::env::var("RETINA_BUFFER_MB").ok().and_then(|v| v.parse::<usize>().ok()) {
        return mb << 20;
    }
    const LOW: usize = 128 << 20;
    let avail = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| m.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<usize>().ok()).map(|kb| kb * 1024));
    let per_thread = std::env::var("RETINA_BUDGET_PER_THREAD_MB").ok().and_then(|v| v.parse::<usize>().ok()).map(|m| m << 20);
    let cap = avail.map(|a| (a / 8).max(LOW)).unwrap_or(1_500_000_000);
    threads.saturating_mul(per_thread.unwrap_or(BUDGET_PER_THREAD)).clamp(LOW, cap.max(LOW))
}

/// Does any slice of this sample have a non-zero `nal_ref_idc`?
pub fn is_reference(d: &[u8], nal_len: usize) -> bool {
    let mut p = 0;
    let mut saw_slice = false;
    while p + nal_len < d.len() {
        let n = d[p..p + nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        let h = d[p + nal_len];
        if matches!(h & 31, 1 | 5) {
            saw_slice = true;
            if h & 0x60 != 0 {
                return true;
            }
        }
        p += nal_len + n;
    }
    !saw_slice
}

/// Is this sample an IDR picture? Reads only as far as its first slice header.
pub fn idr_at(m: &Mp4, s: &super::mp4::Sample, nal_len: usize) -> bool {
    codec::scan_nals(m, s, nal_len, 1, |h| match h[0] & 31 {
        5 => Some(true),
        1 => Some(false),
        _ => None,
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn vpx_key_frames() {
        assert!(super::vpx_key(Codec::Vp9, &[0x82, 0x49, 0x83]));
        assert!(!super::vpx_key(Codec::Vp9, &[0x86, 0x00]));
        assert!(!super::vpx_key(Codec::Vp9, &[0x8a]));
        assert!(super::vpx_key(Codec::Vp9, &[0xb1]));
        assert!(super::vpx_key(Codec::Vp8, &[0x10, 0x02]));
        assert!(!super::vpx_key(Codec::Vp8, &[0x11, 0x02]));
    }

    use super::*;

    #[test]
    fn open_gop_cra_pictures_split_the_runs_and_every_frame_comes_once() {
        // keyint 12, open GOP, 3 B-frames: CRA pictures at 12, 24 and 36 with RASL pictures.
        let v = Video::open(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc_open_gop.mp4")).unwrap();
        assert_eq!(v.soft.len(), 3, "{:?}", v.soft);
        for (&c, &end) in &v.soft {
            assert!(v.syncs.contains(&c) && end > c + 1, "CRA {c}: leading pictures up to {end}");
        }
        let all: Vec<usize> = (0..v.frames()).collect();
        let (plan, work, total) = v.plan(&all, 16, usize::MAX, false, true);
        // One job per CRA period; the one before a CRA also decodes its leading pictures.
        assert_eq!(plan.jobs.len(), 4);
        assert_eq!(work, total);
        let segs: Vec<(usize, usize)> = plan.jobs.iter().flat_map(|j| plan.segs[j.segs.0..j.segs.1].iter().copied()).collect();
        for w in segs.windows(2) {
            assert!(w[0].0 < w[1].0 && w[0].1 > w[1].0 && w[0].1 == v.soft[&w[1].0], "{segs:?}");
        }
        // A hardware decoder's plan keeps to the IDR entry points: one job from sample 0.
        let (hw, _, _) = v.plan(&all, 16, usize::MAX, false, false);
        assert_eq!((hw.jobs.len(), hw.segs.as_slice()), (1, &[(0, v.track().samples.len())][..]));
        // Every frame shown once, in order (the pixels: `tests/codecs.rs` digests).
        let mut got = vec![];
        let n = v.decode(&all, 192 * 108 * 3 / 2, |d, _| d, |d, x| got.push((d, x))).unwrap();
        assert_eq!(n, 48);
        assert!(got.iter().enumerate().all(|(i, &(d, x))| d == i && x == i), "{got:?}");
    }

    #[test]
    fn memory_budget_scales_with_threads_within_the_memory_bounds() {
        if std::env::var_os("RETINA_BUFFER_MB").is_some() || std::env::var_os("RETINA_BUDGET_PER_THREAD_MB").is_some() {
            return;
        }
        let (b1, b8, b16) = (memory_budget(1), memory_budget(8), memory_budget(16));
        // At least 128 MiB; more threads, more budget, up to an eighth of the available memory.
        assert!(b1 >= 128 << 20);
        assert!(b8 >= b1 && b16 >= b8);
        assert!(b8 <= (8 * BUDGET_PER_THREAD).max(128 << 20));
    }

    #[test]
    fn sei_user_data_unregistered_is_read_from_h264_and_hevc_samples() {
        let uuid: [u8; 16] = core::array::from_fn(|i| i as u8 * 17);
        // Payload: UUID + "x\0\0\x01" (the 00 00 01 needs an emulation prevention byte).
        let mut sei = vec![5u8, 20];
        sei.extend_from_slice(&uuid);
        sei.extend_from_slice(&[b'x', 0, 0, 3, 1]);
        sei.push(0x80);
        let sample = |header: &[u8]| {
            let mut nal = header.to_vec();
            nal.extend_from_slice(&sei);
            let mut s = (nal.len() as u32).to_be_bytes().to_vec();
            s.extend_from_slice(&nal);
            // A slice after it.
            s.extend_from_slice(&[0, 0, 0, 2, 0x65, 0x88]);
            s
        };
        let want = vec![(uuid, vec![b'x', 0, 0, 1])];
        assert_eq!(sei_unregistered(Codec::H264, &sample(&[6]), 4), want);
        assert_eq!(sei_unregistered(Codec::Hevc, &sample(&[39 << 1, 1]), 4), want);
        // Another NAL type carries no SEI.
        assert!(sei_unregistered(Codec::H264, &sample(&[1]), 4).is_empty());
    }
}
