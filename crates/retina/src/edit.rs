//! Packet editing with continuous audio and H.264 rendering fallbacks.
//! All codecs run in process.

use crate::media::audio;
use crate::media::codec::Codec;
use crate::media::decode::Video;
use crate::media::encode::{EncodeOpts, H264Writer};
use crate::media::flac;
use crate::media::frame::{self, Yuv};
use crate::media::mp4::{origin, presentation, segments, Kind, Mp4, Track, Unsupported};
use crate::media::mux::{self, secs, ticks, OutSample, OutTrack, Src, MOVIE_TIMESCALE};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Refuses a decoded timeline of `count` samples (from `parts` clips) that is over the limit,
/// whatever memory the process may use.
fn check_pcm_samples(count: usize, parts: usize) -> Result<()> {
    if count > audio::MAX_PCM_SAMPLES {
        let what = if parts > 1 { "joined audio" } else { "the audio" };
        bail!("{what} is too long to hold in memory ({count} samples, limit {}): cut it first", audio::MAX_PCM_SAMPLES);
    }
    Ok(())
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Refuse to write `out` over one of the inputs (under any name: a symlink, a hard link), and
/// create its directory.
pub fn check_output(out: &Path, inputs: &[&Path]) -> Result<()> {
    for i in inputs {
        if crate::ff::stage::same_file(i, out) {
            bail!("the output {} is also an input; write to another file", out.display());
        }
    }
    if let Some(d) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
    }
    Ok(())
}

/// Run `write` on a new file next to `out` and put it in its place when the whole command has
/// succeeded, its readback included: a failure leaves the file that was there.
fn whole(out: &Path, inputs: &[&Path], write: impl FnOnce(PathBuf) -> Result<Value>) -> Result<Value> {
    use crate::ff::stage::{user_names, Staged};
    check_output(out, inputs)?;
    let s = Staged::new(out)?;
    match write(s.path().to_path_buf()) {
        Ok(mut v) => {
            s.commit(true)?;
            v["output"] = json!(out.canonicalize().unwrap_or(out.to_path_buf()).to_string_lossy());
            Ok(v)
        }
        Err(e) => Err(user_names(e, &[s])),
    }
}

/// Packets of `t` in `range`, read from input `input`; times rescaled by `scale` (to another
/// timescale). Decode times follow from the durations when the track is written.
fn copy_samples(t: &Track, range: std::ops::Range<usize>, input: usize, scale: f64) -> Vec<OutSample> {
    // Round boundaries, never the frame interval. Offsets are measured from the
    // rounded decode boundary to the independently rounded composition time.
    let first = t.samples.get(range.start).map_or(0, |s| s.dts);
    let rescale = |x: i64| (x as f64 * scale).round() as i64;
    let mut elapsed = 0i64;
    t.samples[range]
        .iter()
        .map(|s| {
            let dts = rescale(elapsed);
            elapsed += s.duration as i64;
            OutSample {
                src: Src::File(input, s.offset),
                size: s.size,
                duration: (rescale(elapsed) - dts).max(1) as u32,
                cto: rescale(s.cts.saturating_sub(first)).saturating_sub(dts),
                sync: s.sync || t.kind != Kind::Video,
            }
        })
        .collect()
}

/// Composition offsets can be negative (`ctts` version 1, as FFmpeg writes with
/// `negative_cts_offsets`): a copied frame can then be shown before the first decode time, and
/// its edit list entry would need a negative media time, which MP4 reads as an empty edit (the
/// whole edit list is then ignored and hidden frames play). Shift every composition time of
/// `samples` by the returned amount so the earliest is at 0; relative times do not change.
/// Media times in the edit list must be shifted by the same amount.
fn lift_cts(samples: &mut [OutSample]) -> i64 {
    let (mut dts, mut min) = (0i64, 0i64);
    for s in samples.iter() {
        min = min.min(dts.saturating_add(s.cto));
        dts = dts.saturating_add(s.duration as i64);
    }
    let bias = min.saturating_neg();
    if bias > 0 {
        for s in samples.iter_mut() {
            s.cto = s.cto.saturating_add(bias);
        }
    }
    bias
}

/// MOV restarts the decode clock at the first included packet of *each*
/// edit but subtracts one composition delay for the track. Cutting a prefix
/// can change this delay even when all the original seams were aligned.
/// Move whole independent decode runs, including their hidden references.
fn align_edits(samples: &mut [OutSample], edits: &mut [(u64, i64)], ts: u32) -> Result<()> {
    if edits.len() < 2 {
        return Ok(());
    }
    let mut runs = Vec::new();
    let mut dts = 0i64;
    let mut key = 0;
    let mut next = 0;
    let mut delay = 0;
    for (i, s) in samples.iter().enumerate() {
        if s.sync {
            key = i;
        }
        while next < edits.len() && edits[next].1 < 0 {
            next += 1;
        }
        let Some(&(duration, start)) = edits.get(next) else { break };
        let cts = dts + s.cto;
        let len = (secs(duration) * ts as f64).round() as i64;
        if cts >= start && cts < start + len {
            // Shared GOPs cannot be moved independently.
            if runs.last().is_some_and(|&(prev, _, _, _)| prev >= key) {
                return Ok(());
            }
            runs.push((key, next, start - dts, len));
            delay = delay.max(start - dts);
            next += 1;
        }
        dts += s.duration as i64;
    }
    if runs.len() < 2 || runs.iter().all(|r| r.2 == delay) {
        return Ok(());
    }
    let mut end = i64::MIN;
    let mut pad = 0;
    dts = 0;
    for (k, &(first, index, offset, len)) in runs.iter().enumerate() {
        let left = if k == 0 { 0 } else { first };
        let right = runs.get(k + 1).map_or(samples.len(), |r| r.0);
        let shift = delay - offset;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for s in &mut samples[left..right] {
            s.cto += shift;
            lo = lo.min(dts + s.cto);
            dts += s.duration as i64;
            hi = hi.max(dts + s.cto);
        }
        // Keep hidden packets out of adjacent composition windows.
        if lo < end {
            let extra = end - lo;
            let tail = &mut samples[left - 1];
            tail.duration = u32::try_from(tail.duration as i64 + extra).context("video decode interval too long at edit")?;
            dts += extra;
            pad += extra;
            hi += extra;
        }
        edits[index].1 += shift + pad;
        end = hi.max(edits[index].1 + len);
    }
    Ok(())
}

fn out_track(t: &Track, mut samples: Vec<OutSample>, mut edits: Vec<(u64, i64)>, timescale: u32) -> Result<OutTrack> {
    if t.kind == Kind::Video {
        align_edits(&mut samples, &mut edits, timescale)?;
        // Some readers cap the presentation at the sum of decode deltas.
        let span: f64 = edits.iter().map(|e| secs(e.0)).sum();
        let missing = (span * timescale as f64).round() as i64 - samples.iter().map(|s| s.duration as i64).sum::<i64>();
        if missing > 0 {
            if let Some(last) = samples.last_mut() {
                last.duration = u32::try_from(last.duration as i64 + missing).context("video tail too long")?;
            }
        }
    }
    // With a leading empty edit shorter than the last PCM packet,
    // libavformat 63 can subtract the delay again as discard padding.
    // Materialize this sub-packet delay. The added block is smaller
    // than the last block, even for very long silent introductions.
    if t.kind == Kind::Audio && t.codec().starts_with("pcm_") && edits.len() >= 2 && edits[0].1 == -1 && edits[1].1 == 0 {
        let delay = (secs(edits[0].0) * timescale as f64).round() as u32;
        if let Some(last) =
            samples.last().filter(|s| delay > 0 && delay < s.duration && s.size % s.duration == 0 && s.size <= crate::media::mp4::MAX_SAMPLE_BYTES)
        {
            let size = delay * (last.size / last.duration);
            let zero = match t.codec() {
                "pcm_u8" => 128,
                "pcm_mulaw" => 0xff,
                "pcm_alaw" => 0xd5,
                _ => 0,
            };
            let mut silence = Vec::new();
            silence.try_reserve_exact(size as usize).context("not enough memory for PCM delay")?;
            silence.resize(size as usize, zero);
            samples.insert(0, OutSample { src: Src::Mem(silence), size, duration: delay, cto: 0, sync: true });
            let gap = edits.remove(0).0;
            edits[0].0 += gap;
            for (_, mt) in &mut edits[1..] {
                if *mt >= 0 {
                    *mt += delay as i64;
                }
            }
        }
    }
    if t.samples.iter().any(|s| s.sdi != 1) {
        bail!("tracks with several sample descriptions are not supported");
    }
    let e = t.entry();
    if e.raw.is_empty() {
        bail!("{} {} cannot be copied into MP4", if t.kind == Kind::Video { "video" } else { "audio" }, t.codec());
    }
    Ok(OutTrack {
        kind: t.kind,
        timescale,
        entry: e.raw.clone(),
        samples,
        edits,
        width: if t.kind == Kind::Video { e.display_width() } else { 0 },
        height: e.height as u32,
        rotation: t.rotation,
        mirror: t.mirror,
        language: t.language,
    })
}

/// Can this audio track be copied into an MP4 as it is? (Vorbis and PCM from Matroska cannot:
/// they are decoded and written again, as FLAC unless `--audio` asks otherwise.)
fn copyable(t: &Track) -> bool {
    !t.entry().raw.is_empty()
}

/// A stretch of a track's presentation timeline: silence, or `secs` of media from media
/// time `m0` (track timescale).
#[derive(Clone, Copy, Debug)]
enum Piece {
    Gap(f64),
    Media(i64, f64),
}

/// `[a, a + len)` of the presentation timeline of `t` as pieces, in order. Media pieces never
/// run past the media (the rest of their stretch is a gap).
fn pieces(t: &Track, movie_ts: u32, a: f64, len: f64) -> Vec<Piece> {
    let ts = t.timescale.max(1) as f64;
    let media_end = t.media_end();
    let b = a + len;
    let mut out = vec![];
    let mut cursor = a;
    for sg in segments(t, movie_ts) {
        let (s0, s1) = (sg.start.max(cursor), (sg.start + sg.dur).min(b));
        if s1 <= s0 {
            continue;
        }
        if s0 > cursor {
            out.push(Piece::Gap(s0 - cursor));
        }
        match sg.media {
            None => out.push(Piece::Gap(s1 - s0)),
            Some(mt) => {
                let offset = (s0 - sg.start) * ts;
                let mut m0 = mt + offset.round() as i64;
                // A joined track can end on the floor of a fractional
                // sample. Rounding the next cut's start up as well can
                // lose more than a sample. Use the earlier boundary only
                // when the declared span would otherwise be cut short.
                if t.kind == Kind::Audio
                    && offset.round() > offset.floor()
                    && media_end - m0 < ((s1 - s0) * ts + 1e-7).floor() as i64
                    && (s1 - sg.start) * ts - ((media_end - mt) as f64) < 1. - 1e-7
                {
                    m0 -= 1;
                }
                let d = (s1 - s0).min((media_end - m0) as f64 / ts);
                if d > 0.0 {
                    out.push(Piece::Media(m0, d));
                }
                if d < s1 - s0 {
                    out.push(Piece::Gap(s1 - s0 - d.max(0.0)));
                }
            }
        }
        cursor = s1;
    }
    out
}

/// Build output edit-list entries `(ticks, Some(media_time) | None)` for `[a, a + len)` of
/// video track `vt`, preserving multi-segment edit lists (including skipped media ranges and
/// internal empty gaps) so hidden frames are never restored. Returns the ticks added to `out`.
#[allow(clippy::too_many_arguments)]
fn video_piece_edits(
    vt: &Track,
    movie_ts: u32,
    pres: &[Option<f64>],
    a: f64,
    len: f64,
    copied: &[OutSample],
    ks: usize,
    scale: f64,
    voff: i64,
    residual: &mut f64,
    out: &mut Vec<(u64, Option<i64>)>,
) -> u64 {
    let mut new_cts = Vec::with_capacity(copied.len());
    let mut dts = 0i64;
    for s in copied {
        new_cts.push(dts.saturating_add(s.cto));
        dts = dts.saturating_add(s.duration as i64);
    }
    let dts0 = vt.samples.get(ks).map(|s| s.dts).unwrap_or(0);
    // The copied samples that are shown, by presentation time: each piece finds its earliest
    // one with a binary search, so the whole pass is O((samples + edits) log samples) instead
    // of a scan of every copied sample per piece.
    let mut shown: Vec<(f64, usize)> = (ks..ks + copied.len()).filter_map(|i| pres.get(i).copied().flatten().map(|pt| (pt, i))).collect();
    shown.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
    let mut ps = pieces(vt, movie_ts, a, len);
    while matches!(ps.last(), Some(Piece::Gap(_))) {
        ps.pop();
    }
    let mut pos = *residual;
    let mut cur_t = a;
    let mut covered = 0;
    for p in ps {
        let (seg_len, m) = match p {
            Piece::Gap(d) => {
                cur_t += d;
                (d, None)
            }
            Piece::Media(m0, d) => {
                let s0 = cur_t;
                let s1 = cur_t + d;
                cur_t = s1;
                // Anchor to the earliest visible sample in this piece so floating-point
                // rounding never pushes `media_time` past the sample's CTS and hides it.
                let k = shown.partition_point(|&(pt, _)| pt < s0 - 1e-6);
                let anchor = shown.get(k).copied().filter(|&(pt, _)| pt < s1 - 1e-6);
                let media_time = match anchor {
                    Some((pt, i)) if (pt - s0).abs() < 1e-6 => voff + new_cts[i - ks],
                    Some((_, i)) => voff + new_cts[i - ks] + (((m0 - vt.samples[i].cts) as f64) * scale).round() as i64,
                    None => voff + (((m0 - dts0) as f64) * scale).round() as i64,
                };
                (d, Some(media_time))
            }
        };
        let t0 = ticks(pos);
        pos += seg_len;
        let dur = ticks(pos) - t0;
        if dur == 0 {
            continue;
        }
        covered += dur;
        match out.last_mut() {
            Some(last) if m.is_none() && last.1.is_none() => last.0 += dur,
            _ => out.push((dur, m)),
        }
    }
    *residual = (pos - secs(covered)).max(0.);
    covered
}

/// Seconds of sound in `pieces`, up to the end of the last media piece.
fn sound_len(pieces: &[Piece]) -> f64 {
    let end = pieces.iter().rposition(|p| matches!(p, Piece::Media(..))).map(|i| i + 1).unwrap_or(0);
    pieces[..end]
        .iter()
        .map(|p| match *p {
            Piece::Gap(d) | Piece::Media(_, d) => d,
        })
        .sum()
}

/// How an edit writes its audio track (`--audio`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioMode {
    /// Copy the packets when the output plays the whole source track unchanged, FLAC
    /// otherwise.
    Auto,
    /// Always decode and store losslessly as FLAC.
    Flac,
    /// Opus (lossy, small), 48 kHz mono or stereo.
    Opus,
    /// 16-bit PCM (`ipcm`), 48 kHz mono or stereo: exact but large, and not played by Firefox.
    Pcm,
    /// The packets as they are, as FFmpeg's `-c copy` writes them: a cut keeps the packets
    /// that cover it (and the decoder pre-roll before it) and an edit list shows the cut; a
    /// join puts every packet of each clip one after the other. Refused where a packet copy
    /// cannot be made (a track MP4 cannot hold, clips with different audio settings).
    Copy,
}

impl AudioMode {
    pub const NAMES: [&'static str; 4] = ["auto", "flac", "opus", "pcm"];

    pub fn parse(s: &str) -> Result<AudioMode> {
        Ok(match s {
            "auto" => AudioMode::Auto,
            "flac" => AudioMode::Flac,
            "opus" => AudioMode::Opus,
            "pcm" => AudioMode::Pcm,
            _ => bail!("unknown audio mode {s:?}: use auto, flac, opus or pcm"),
        })
    }
}

/// The sound of one stretch of the output timeline.
enum Sound<'a> {
    Silent,
    /// The track's presentation timeline from `from` seconds (the clip's first frame).
    Track {
        m: &'a Mp4,
        t: &'a Track,
        input: usize,
        from: f64,
    },
    /// Decoded audio starting where the stretch starts.
    Decoded(audio::Pcm),
}

/// One stretch of the output timeline, in movie ticks.
struct Part<'a> {
    sound: Sound<'a>,
    start: u64,
    len: u64,
}

/// The whole of `t` copied packet for packet, when the output plays exactly what the source
/// track plays: one stretch of sound (no leading delay, no gap, no other clip), starting
/// where the output starts and ending within it. Cutting into a packet or restarting a decoder
/// is left to the readers' handling of priming and edit lists, which differs between players,
/// so anything else is decoded and written again. PCM and ALAC are always written again: FLAC
/// holds them exactly and browsers play it.
fn whole_copy(m: &Mp4, t: &Track, input: usize, from: f64, len: u64) -> Result<Option<OutTrack>> {
    if !copyable(t) || t.codec().starts_with("pcm") || t.codec() == "alac" || t.samples.is_empty() {
        return Ok(None);
    }
    let half_tick = 0.5 / MOVIE_TIMESCALE as f64;
    // What the track plays from the output's start on (a delay before it is not part of it).
    let segs: Vec<_> = segments(t, m.movie_timescale).into_iter().filter(|s| s.start + s.dur > from + half_tick).collect();
    let [sg] = segs.as_slice() else { return Ok(None) };
    let Some(mt) = sg.media else { return Ok(None) };
    if (sg.start - from).abs() > half_tick || sg.dur > secs(len) + half_tick || sg.dur <= 0. {
        return Ok(None);
    }
    let samples = copy_samples(t, 0..t.samples.len(), input, 1.0);
    let edits = if t.edits.is_empty() { vec![] } else { vec![(ticks(sg.dur).clamp(1, len), mt - t.samples[0].dts)] };
    let mut track = out_track(t, samples, edits, t.timescale)?;
    // Chromium and Firefox discard Opus `PreSkip` on top of the edit's media time; other
    // readers discard the media time only. When the edit already skips the priming, state
    // it there alone (see `audio::opus_exact`).
    if t.codec() == "opus" {
        if let (Some(i), Some(&(_, media))) = (track.entry.windows(4).position(|w| w == b"dOps"), track.edits.first()) {
            let at = i + 6;
            if let Some(pre) = track.entry.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as i64) {
                if pre > 0 && media >= pre {
                    track.entry[at..at + 2].copy_from_slice(&[0, 0]);
                }
            }
        }
    }
    Ok(Some(track))
}

/// Packets an audio decoder needs before the first one it outputs: AAC and MP3 overlap one
/// frame; Opus asks for 80 ms (RFC 7845).
fn preroll(t: &Track) -> i64 {
    match t.codec() {
        "opus" => (0.08 * t.timescale as f64).round() as i64,
        "aac" | "mp3" => t.samples.first().map_or(1024, |s| s.duration as i64),
        _ => 0,
    }
}

/// [`AudioMode::Copy`]: the audio of `parts` as packets. One part (a cut): the packets that
/// cover it plus the decoder's pre-roll, an edit list showing exactly the stretch. Several
/// parts (a join): every packet of each clip in turn, as FFmpeg's concat demuxer copies them.
fn copy_parts(parts: &[Part]) -> Result<Option<OutTrack>> {
    let refuse = |why: String| -> Result<Option<OutTrack>> { Err(crate::ff::args::unsupported(format!("audio stream copy: {why}; re-encode it (-c:a aac)"))) };
    let tracks: Vec<(&Mp4, &Track, usize, f64, u64)> = parts
        .iter()
        .filter_map(|p| match &p.sound {
            Sound::Track { m, t, input, from } => Some((*m, *t, *input, *from, p.len)),
            _ => None,
        })
        .collect();
    if tracks.is_empty() {
        return Ok(None);
    }
    if tracks.len() != parts.len() {
        return refuse("a clip without sound would leave a gap a packet copy cannot fill".into());
    }
    let (_, t0, ..) = tracks[0];
    for (_, t, ..) in &tracks {
        if !copyable(t) || t.samples.iter().any(|s| s.sdi != 1) {
            return refuse(format!("{} audio cannot be copied into MP4", t.codec()));
        }
        if t.entry().raw != t0.entry().raw || t.timescale != t0.timescale {
            return refuse("the clips' audio settings differ".into());
        }
    }
    if let [(m, t, input, from, len)] = tracks[..] {
        let ts = t.timescale.max(1) as f64;
        let ps = pieces(t, m.movie_timescale, from, secs(len));
        let media: Vec<(i64, f64)> = ps.iter().filter_map(|p| if let Piece::Media(m0, d) = p { Some((*m0, *d)) } else { None }).collect();
        let (Some(&(lo, _)), Some(&(m_last, d_last))) = (media.first(), media.last()) else { return Ok(None) };
        let hi = m_last + (d_last * ts).round() as i64;
        // Packets from the one holding `lo` (less the pre-roll) to the one holding `hi`.
        let want_lo = lo - preroll(t);
        let first = t.samples.iter().rposition(|s| s.cts <= want_lo).unwrap_or(0);
        let last = t.samples.iter().position(|s| s.cts + s.duration as i64 >= hi).unwrap_or(t.samples.len() - 1);
        let base = t.samples[first].cts;
        let samples = copy_samples(t, first..last + 1, input, 1.0);
        let edits = ps
            .iter()
            .map(|p| match p {
                Piece::Gap(g) => (ticks(*g), -1),
                Piece::Media(m0, d) => (ticks(*d), m0 - base),
            })
            .filter(|e| e.0 > 0)
            .collect();
        return Ok(Some(out_track(t, samples, edits, t.timescale)?));
    }
    // A join: each clip's packets in turn, read from its own input.
    let mut samples = vec![];
    for (_, t, input, ..) in &tracks {
        samples.extend(copy_samples(t, 0..t.samples.len(), *input, 1.0));
    }
    Ok(Some(out_track(t0, samples, vec![], t0.timescale)?))
}

/// The first audio track of `path` copied packet for packet, as `-c:a copy` beside a
/// re-encoded video writes it (FFmpeg keeps the packets, the priming and the edit list), with
/// the file its samples are read from (input 0 of the MP4 writer). None: the file has no
/// audio track that can be copied whole into MP4.
///
/// `window`: only the stretch `[from, from + len)` of the source's timeline (an input or
/// output `-ss`/`-t`/`-to`), its packets copied as [`AudioMode::Copy`] cuts them.
pub fn audio_copy(path: &Path, window: Option<(f64, Option<f64>)>) -> Result<Option<(OutTrack, Mp4)>> {
    let m = Mp4::open(path)?;
    let Some(t) = m.tracks.iter().find(|t| t.kind == Kind::Audio && !t.samples.is_empty()) else { return Ok(None) };
    let track = match window {
        None => whole_copy(&m, t, 0, 0.0, ticks(m.duration_s().max(0.001)))?,
        Some((from, len)) => {
            let len = len.unwrap_or(m.duration_s() - from);
            if len <= 0.0 {
                return Ok(None);
            }
            let part = Part { sound: Sound::Track { m: &m, t, input: 0, from }, start: 0, len: ticks(len) };
            copy_parts(&[part])?
        }
    };
    Ok(track.map(|tr| (tr, m)))
}

/// The first track of a kind whole: every packet, with its edit list. Samples are read from
/// input 0 of the writer.
pub fn whole_track(m: &Mp4, kind: Kind) -> Option<OutTrack> {
    let t = m.tracks.iter().find(|t| t.kind == kind && !t.samples.is_empty())?;
    let samples = t.samples.iter().map(|s| OutSample { src: Src::File(0, s.offset), size: s.size, duration: s.duration, cto: s.cts - s.dts, sync: s.sync });
    let mut edits: Vec<(u64, i64)> = t.edits.iter().map(|e| (ticks(e.duration as f64 / m.movie_timescale.max(1) as f64), e.media_time)).collect();
    // Matroska states when each frame is shown; the track written here starts at its first packet.
    // An edit list keeps what the track starts after the file does, as FFmpeg's timeline has both,
    // and takes off the decoder's delay of a stream with B-frames.
    if m.container != "mp4" {
        use crate::ff::probe::{file_start_s, track_start_s};
        let d0 = t.samples[0].dts;
        let delay = t.samples.iter().map(|s| s.cts).min().unwrap_or(d0) - d0;
        let late = ticks((track_start_s(m, t) - file_start_s(m).unwrap_or(0.0)).max(0.0));
        edits.retain(|e| e.1 >= 0);
        edits.iter_mut().for_each(|e| e.1 = (e.1 - d0).max(0));
        if edits.is_empty() && (late > 0 || delay > 0) {
            let len: i64 = t.samples.iter().map(|s| i64::from(s.duration)).sum();
            edits.push((ticks(len as f64 / t.timescale.max(1) as f64), delay));
        }
        if late > 0 {
            edits.insert(0, (late, -1));
        }
    }
    Some(OutTrack {
        kind,
        timescale: t.timescale,
        entry: t.entry().raw.clone(),
        samples: samples.collect(),
        edits,
        width: t.tkhd_w.round() as u32,
        height: t.tkhd_h.round() as u32,
        rotation: t.rotation,
        mirror: t.mirror,
        language: t.language,
    })
}

/// Where to start decoding `t` for the stretch of `len` seconds at `from`: `from`, which the
/// decoder rounds to the nearest sample (half a sample up), or the sample before when the
/// stretch starts within a sample and the nearest one would leave the track a sample short
/// of the stretch while the earlier one does not (as [`pieces`] and a packet copy did).
fn start_sample(m: &Mp4, t: &Track, from: f64, len: f64) -> f64 {
    let ts = t.timescale.max(1) as f64;
    if t.timescale != t.entry().sample_rate {
        return from;
    }
    let Some(sg) = segments(t, m.movie_timescale).into_iter().find(|sg| sg.start <= from && from < sg.start + sg.dur) else { return from };
    let Some(mt) = sg.media else { return from };
    let offset = (from - sg.start) * ts;
    let (near, floor) = ((offset + 1e-7).round(), (offset + 1e-7).floor());
    let need = (len * ts + 1e-7).floor() as i64;
    let left = |k: f64| t.media_end() - (mt + k as i64);
    if near > floor && left(near) < need && left(floor) >= need {
        sg.start + (floor + 1e-6) / ts
    } else {
        from
    }
}

/// The longest audio Opus mode writes as FLAC instead (48 kHz samples).
const OPUS_MIN_FRAMES: usize = 960 - 312;

/// Channel masks FLAC implies for 3 to 8 channels (its default orders, the same as WAV's).
fn flac_default_mask(channels: usize) -> u32 {
    match channels {
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3F,
        7 => 0x70F,
        8 => 0x63F,
        _ => 0,
    }
}

/// Lossy codecs: their decoded output is stored at 16 bits.
fn lossy(codec: &str) -> bool {
    matches!(codec, "aac" | "mp3" | "opus" | "vorbis" | "ac3" | "eac3")
}

/// The output audio track for `parts` laid end to end on a `total`-tick timeline, and how it
/// was made (`copied`, `flac`, `opus` or `pcm`). Every stretch is decoded to one sample
/// timeline (zeros where there is no sound, each clip at the sample its ticks give) and
/// encoded once. `fill_tail`: the track lasts the whole timeline (a join), instead of ending
/// with the last sound (a cut). `None`: no sound anywhere.
fn build_audio(
    parts: Vec<Part>,
    total: u64,
    mode: AudioMode,
    bitrate: i32,
    fill_tail: bool,
    opus_flag: &str,
    notes: &mut Vec<String>,
) -> Result<Option<(OutTrack, &'static str)>> {
    if mode == AudioMode::Copy {
        return Ok(copy_parts(&parts)?.map(|t| (t, "copied")));
    }
    if let ([Part { sound: Sound::Track { m, t, input, from }, len, .. }], AudioMode::Auto) = (parts.as_slice(), mode) {
        if let Some(track) = whole_copy(m, t, *input, *from, *len)? {
            return Ok(Some((track, "copied")));
        }
    }
    // A gap in the audio's timestamps (a recorder whose sound stopped while its picture went
    // on) is not kept when the sound is decoded (a copied track keeps its timestamps): the
    // sound on each side plays back to back. Said, not hidden.
    for p in &parts {
        if let Sound::Track { m, t, from, .. } = &p.sound {
            // A jump before the end of the stretch moves the sound in it (presentation times,
            // the clock of `from`).
            if let Some((at, gap)) = t.timestamp_jump.filter(|j| j.0 < from + secs(p.len)) {
                let n = format!(
                    "the audio of {} jumps {gap:.3} s ahead at {at:.3} s of its timestamps (its sound stopped while the picture went on): the sound after the jump is placed right after the sound before it, so it plays {gap:.3} s early against the picture",
                    m.path.display()
                );
                if !notes.contains(&n) {
                    notes.push(n);
                }
            }
        }
    }
    // What the decoded stretches, the largest one's working copies and the encoded track will
    // take, checked before anything is decoded (an estimate from the sample entries).
    let mut need = 0u64;
    let mut largest = 0u64;
    let (mut out_rate, mut out_ch) = (0u64, 1u64);
    for p in &parts {
        let bytes = match &p.sound {
            Sound::Silent => 0,
            Sound::Decoded(pcm) => {
                out_rate = out_rate.max(pcm.rate as u64);
                out_ch = out_ch.max(pcm.channels as u64);
                0
            }
            Sound::Track { t, .. } => {
                let e = t.entry();
                // The entry's rate (STREAMINFO's for FLAC); the media clock only when the entry
                // has none (a 90 kHz clock is not 90 kHz of samples).
                let r = if audio::RATES.contains(&e.sample_rate) { e.sample_rate } else { t.timescale } as u64;
                // HE-AAC states its core rate and decodes at twice it.
                let r = if t.codec() == "aac" && r <= 24_000 { 2 * r } else { r };
                out_rate = out_rate.max(r);
                out_ch = out_ch.max(e.channels.max(1) as u64);
                (secs(p.len) * r as f64).ceil() as u64 * e.channels.max(1) as u64 * 4
            }
        };
        need = need.saturating_add(bytes);
        largest = largest.max(bytes);
    }
    // FLAC: its frames, at most the 24-bit samples; Opus and PCM: the whole float timeline too.
    let per_sample = if matches!(mode, AudioMode::Opus | AudioMode::Pcm) { 4 + 2 } else { 3 };
    let timeline = (secs(total) * out_rate as f64).ceil() as u64 * out_ch.min(8) * per_sample;
    crate::media::reserve_check(need.saturating_add(2 * largest).saturating_add(timeline), "the decoded audio")?;
    // Decode each stretch, with the sound it declares (for the last-sample rounding below).
    let mut decoded: Vec<(Option<audio::Pcm>, f64, &Part)> = vec![];
    let mut sources: Vec<(String, u16)> = vec![];
    for (k, p) in parts.iter().enumerate() {
        match &p.sound {
            Sound::Silent => decoded.push((None, 0., p)),
            Sound::Decoded(pcm) => {
                sources.push((pcm.codec.clone(), 0));
                decoded.push((Some(pcm.clone()), pcm.duration_s(), p));
            }
            Sound::Track { m, t, from, .. } => {
                let len_s = secs(p.len);
                let from = &start_sample(m, t, *from, len_s);
                // The stretch's slot on the timeline holds every sample that starts within it
                // (seams floor cumulatively, so a slot can be one sample longer than its
                // length rounds to): decode them all at the track's rate rather than repeat
                // the last one. The edit list still ends the sound where it ends.
                // Two more samples than the slot, where the track has them, so that a resampled
                // stretch still fills its slot at the output rate from real samples (the run is
                // cut at the slot; the edit list still ends the sound where it ends).
                // The track's rate as its decoder reads it (the media clock when the entry
                // states none, as FFmpeg writes for rates above 65535 Hz).
                let r = if audio::RATES.contains(&t.entry().sample_rate) { t.entry().sample_rate } else { t.timescale.max(1) } as u128;
                let at_r = |x: u64| x as u128 * r / MOVIE_TIMESCALE as u128;
                let slot = (at_r(p.start + p.len) - at_r(p.start)) as f64 / r as f64;
                let mut pcm = audio::decode_window(m, t, *from, from + len_s.max(slot) + 2. / r as f64).map_err(|e| {
                    let which = if parts.len() > 1 { format!("of clip {} ", k + 1) } else { String::new() };
                    if format!("{e:#}").contains("not enough memory") {
                        e.context(format!("not enough memory to decode the audio {which}: cut or join fewer clips at once"))
                    } else {
                        e.context(format!(
                            "cannot preserve the audio: the audio {which}could not be decoded. To leave the sound out on purpose, use mux --strip-audio first"
                        ))
                    }
                })?;
                pcm.samples.shrink_to_fit();
                let mut declared = sound_len(&pieces(t, m.movie_timescale, *from, len_s));
                // A track can end on the floor of a fractional sample.
                if len_s - declared > 0. && len_s - declared < 1. / pcm.rate.max(1) as f64 && t.edits.last().is_none_or(|e| e.media_time >= 0) {
                    declared = len_s;
                }
                sources.push((t.codec().to_string(), t.entry().sample_size));
                decoded.push((Some(pcm), declared, p));
            }
        }
    }
    let heard: Vec<&audio::Pcm> = decoded.iter().filter_map(|d| d.0.as_ref()).filter(|p| p.frames() > 0).collect();
    if heard.is_empty() {
        return Ok(None);
    }
    // One rate and one layout: the sources' own when they agree, otherwise the highest rate
    // and stereo (mono and stereo sources) or a stereo downmix (more channels).
    let same_rate = heard.iter().all(|p| p.rate == heard[0].rate);
    let same_layout = heard.iter().all(|p| p.channels == heard[0].channels && p.channel_mask == heard[0].channel_mask);
    let max_ch = heard.iter().map(|p| p.channels).max().unwrap_or(1);
    let heard_channels = max_ch;
    let (rate, channels) = match mode {
        AudioMode::Opus | AudioMode::Pcm => (48_000, max_ch.min(2)),
        _ => {
            let rate = if same_rate { heard[0].rate } else { heard.iter().map(|p| p.rate).max().unwrap() };
            let c = heard[0].channels;
            let keep = same_layout && (c <= 2 || (c <= 8 && heard[0].channel_mask == flac_default_mask(c)));
            (rate, if keep { c } else { max_ch.min(2) })
        }
    };
    if !same_rate && matches!(mode, AudioMode::Auto | AudioMode::Flac) {
        let mut rates: Vec<u32> = heard.iter().map(|p| p.rate).collect();
        rates.sort_unstable();
        rates.dedup();
        notes.push(format!(
            "the clips' audio has different sample rates ({} Hz): resampled once to {rate} Hz",
            rates.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    let at = |t: u64| (t as u128 * rate as u128 / MOVIE_TIMESCALE as u128) as usize;
    let count = at(total).saturating_mul(channels);
    check_pcm_samples(count, parts.len())?;
    // The timeline is the stretches of sound at their frames, zeros between them: each one is
    // put in its final form (rate, layout, silences) as it comes, and the encoder reads blocks
    // across them. No buffer of the whole timeline is made for FLAC.
    let mut runs: Vec<(usize, Vec<f32>)> = vec![];
    runs.try_reserve_exact(decoded.len()).context("not enough memory for the audio")?;
    let mut end = 0usize;
    for (pcm, declared, p) in decoded {
        let Some(pcm) = pcm.filter(|p| p.frames() > 0) else { continue };
        if pcm.channels > channels {
            notes.extend(audio::downmix_note(&pcm, channels == 1).filter(|n| !notes.contains(n)));
        }
        let resampled = pcm.rate != rate;
        // Runs of digital silence (1 ms or more) in the source stay digital silence: the
        // resampler's ringing must not reach into them.
        let mut quiet = vec![];
        if resampled {
            let (c, r0) = (pcm.channels.max(1), pcm.rate as u64);
            let mut run = None;
            for (i, f) in pcm.samples.chunks_exact(c).chain(std::iter::once(&[1f32][..])).enumerate() {
                match (f.iter().all(|&x| x == 0.), run) {
                    (true, None) => run = Some(i),
                    (false, Some(a)) => {
                        if (i - a) as u64 * 1000 >= r0 {
                            let to = |k: usize| ((k as u64 * rate as u64 + r0 / 2) / r0) as usize;
                            quiet.push((to(a), to(i)));
                        }
                        run = None;
                    }
                    _ => {}
                }
            }
        }
        let pcm = if resampled { audio::resample(&pcm, rate)? } else { pcm };
        let pcm = if pcm.channels == channels { pcm } else { audio::remix(&pcm, channels) };
        let (from, to) = (at(p.start), at(p.start + p.len));
        let n = pcm.frames().min(to - from);
        let mut run = pcm.samples;
        run.truncate(n * channels);
        for &(a, b) in &quiet {
            let (a, b) = (a.min(n), b.min(n));
            run[a * channels..b * channels].fill(0.);
        }
        // The decoder rounds on the source clock and the clip may start on a fractional
        // sample: hold the last value for up to two samples, only through declared sound.
        let through = at(p.start + ticks(declared).min(p.len));
        let placed = from + n;
        if n > 0 && placed < through && through - placed <= 2 {
            let last = run[(n - 1) * channels..n * channels].to_vec();
            for _ in placed..through {
                run.try_reserve(channels).context("not enough memory for the audio")?;
                run.extend_from_slice(&last);
            }
        }
        // Resampling rings into the silence the source declares: keep it silent.
        if resampled {
            if let Sound::Track { m, t, from: a, .. } = &p.sound {
                let mut pos = 0.;
                for piece in pieces(t, m.movie_timescale, *a, secs(p.len)) {
                    match piece {
                        Piece::Media(_, d) => pos += d,
                        Piece::Gap(d) => {
                            let (g0, g1) = (at(p.start + ticks(pos).min(p.len)), at(p.start + ticks(pos + d).min(p.len)));
                            let len = run.len() / channels;
                            let (g0, g1) = (g0.saturating_sub(from).min(len), g1.saturating_sub(from).min(len));
                            run[g0 * channels..g1 * channels].fill(0.);
                            pos += d;
                        }
                    }
                }
            }
        }
        let stop = (from + run.len() / channels).min(to);
        run.truncate((stop - from) * channels);
        run.shrink_to_fit();
        end = end.max(stop);
        if !run.is_empty() {
            runs.push((from, run));
        }
    }
    let frames = if fill_tail { at(total) } else { end };
    if frames == 0 {
        return Ok(None);
    }
    // `fill(first, n, buf)`: frames [first, first + n) of the timeline into `buf`.
    let fill = |first: usize, n: usize, buf: &mut Vec<f32>| {
        let base = buf.len();
        buf.resize(base + n * channels, 0.);
        let k = runs.partition_point(|(f, r)| f + r.len() / channels <= first);
        for (f, r) in &runs[k..] {
            if *f >= first + n {
                break;
            }
            let a = first.max(*f);
            let b = (first + n).min(f + r.len() / channels);
            buf[base + (a - first) * channels..base + (b - first) * channels].copy_from_slice(&r[(a - f) * channels..(b - f) * channels]);
        }
    };
    // The track's length on the movie clock: the whole timeline, or its last sound.
    let len = if frames == at(total) { total } else { ((frames as u128 * MOVIE_TIMESCALE as u128).div_ceil(rate as u128) as u64).min(total) };
    // libavformat 62/63 decode no sample of an Opus track shorter than its first packet's
    // sound (960 - 312 samples at 48 kHz): such a track is written losslessly instead.
    let mode = if mode == AudioMode::Opus && frames <= OPUS_MIN_FRAMES {
        notes.push(format!("the audio lasts {frames} samples, too short for Opus in MP4 (FFmpeg decodes none under 649): written as FLAC instead"));
        AudioMode::Flac
    } else {
        mode
    };
    // Opus and PCM encode a whole timeline.
    let whole = || -> Result<audio::Pcm> {
        let mut samples = vec![];
        samples.try_reserve_exact(frames * channels).context("not enough memory for the audio")?;
        fill(0, frames, &mut samples);
        Ok(audio::Pcm { channel_mask: 0, rate, channels, samples, codec: String::new() })
    };
    match mode {
        AudioMode::Auto | AudioMode::Flac | AudioMode::Copy => {
            let exact16 = runs.iter().all(|(_, r)| {
                r.iter().all(|&x| {
                    let v = x as f64 * 32768.;
                    v == v.round()
                })
            });
            let bits = if exact16 || sources.iter().all(|(c, _)| lossy(c)) { 16 } else { 24 };
            let track = flac::track_from(frames, channels, rate, bits, len, &fill)?;
            if mode == AudioMode::Auto {
                // Lossless is the default; say what it is lossless for, what it costs and how
                // to make it small.
                let bytes: u64 = track.samples.iter().map(|s| s.size as u64).sum();
                let per_minute = bytes as f64 / (frames as f64 / rate as f64 / 60.);
                let mut steps = vec![];
                if !same_rate {
                    steps.push("resampling");
                }
                if heard_channels > channels {
                    steps.push("a downmix");
                }
                // Whether any sample had to be rounded to the stream's depth (lossy decoders' and
                // wide PCM's output).
                let scale = (1u64 << (bits - 1)) as f64;
                if runs.iter().any(|(_, r)| r.iter().any(|&x| (x as f64 * scale).fract() != 0.)) {
                    steps.push(if bits == 16 { "rounding to 16 bits" } else { "rounding to 24 bits" });
                }
                let after = if steps.is_empty() { String::new() } else { format!(" after {}", steps.join(" and ")) };
                notes.push(format!(
                    "audio written as FLAC ({bits}-bit, {rate} Hz, {channels} ch), lossless for the decoded samples{after}: {bytes} bytes, {:.1} MB per minute; `{opus_flag}` writes about 1 MB per minute (lossy)",
                    per_minute / 1e6
                ));
            }
            Ok(Some((track, "flac")))
        }
        AudioMode::Pcm => {
            notes.push("audio written as requested as 48 kHz 16-bit PCM (ipcm): exact, large, and not played by Firefox".into());
            Ok(Some((pcm_track(&whole()?, len), "pcm")))
        }
        AudioMode::Opus => {
            notes.push(
                "audio encoded as requested to Opus (lossy; players differ in how they skip its priming, so the first and last milliseconds can differ)".into(),
            );
            Ok(Some((audio::opus_exact(whole()?, bitrate, len)?, "opus")))
        }
    }
}

/// A video track copied whole from its first displayed frame (a leading delay is dropped:
/// the output starts on that frame), its edit list rebased to the copied decode times, which
/// start at 0. Returns the track and its presentation length in seconds.
fn video_whole(m: &Mp4, t: &Track, input: usize) -> Result<(OutTrack, f64)> {
    let mut samples = copy_samples(t, 0..t.samples.len(), input, 1.0);
    let bias = lift_cts(&mut samples);
    let dts0 = t.samples.first().map(|s| s.dts).unwrap_or(0) - bias;
    let mut edits: Vec<(u64, i64)> = vec![];
    let mut pos = 0.0;
    for sg in segments(t, m.movie_timescale) {
        // Boundaries from the running position: the segments add up to the whole length.
        let t0 = if edits.is_empty() && sg.media.is_none() { 0 } else { ticks(pos) };
        if !(edits.is_empty() && sg.media.is_none()) {
            pos += sg.dur;
        }
        let d = ticks(pos) - t0;
        match sg.media {
            None if edits.is_empty() => {}
            None => edits.push((d, -1)),
            Some(mt) if d > 0 => edits.push((d, mt - dts0)),
            Some(_) => {}
        }
    }
    let total = secs(edits.iter().map(|e| e.0).sum());
    Ok((out_track(t, samples, edits, t.timescale)?, total))
}

/// What two video tracks must share to be one track: the decoder configuration. VP8 and VP9
/// frames carry their own headers, so only what a `vpcC` says about the stream as a whole
/// counts (profile, bit depth and chroma), not the bytes a muxer chose around it: a WebM and
/// its copy in MP4 are the same stream.
fn stream_config(t: &Track) -> Vec<u8> {
    let c = &t.entry().config;
    match t.codec() {
        "vp8" => vec![],
        "vp9" => vec![c.get(4).copied().unwrap_or(0), c.get(6).copied().unwrap_or(0) & 0xFE],
        _ => c.clone(),
    }
}

fn video_track(m: &Mp4) -> Result<(usize, &Track)> {
    let i = m.tracks.iter().position(|t| t.kind == Kind::Video && !t.samples.is_empty()).ok_or_else(|| anyhow!("{} has no video stream", m.path.display()))?;
    Ok((i, &m.tracks[i]))
}

struct JoinCheck {
    pts: Vec<f64>,
    end: u64,
    audio: bool,
    /// The audio packets were copied ([`AudioMode::Copy`]): the track ends where its packets
    /// end, as FFmpeg's concat demuxer leaves it, not with the video.
    copied_audio: bool,
}

impl JoinCheck {
    fn verify(&self, m: &Mp4, v: &Video) -> Result<()> {
        let tolerance = 2.0 / MOVIE_TIMESCALE as f64;
        if let Some((i, (got, want))) = v.pts.iter().zip(&self.pts).enumerate().find(|(_, (a, b))| (*a - *b).abs() > tolerance) {
            bail!("frame {i} would start at {got:.7} instead of {want:.7} s");
        }
        if self.audio && m.audio().is_none() {
            bail!("joined audio track is missing");
        }
        for t in &m.tracks {
            // An edit may promise more than its packets actually contain. Check
            // both its declared end and the media available to play through it.
            let ts = t.timescale.max(1) as f64;
            let media_end = t.media_end();
            let mut end = 0.;
            let slack = tolerance + 1. / ts;
            for sg in segments(t, m.movie_timescale) {
                if let Some(start) = sg.media {
                    if (media_end - start) as f64 / ts + slack < sg.dur {
                        bail!("{} packets end before the edit finishes", t.codec());
                    }
                }
                end = sg.start + sg.dur;
            }
            if (end - secs(self.end)).abs() > slack && !(self.copied_audio && t.kind == Kind::Audio) {
                bail!("{} ends at {end:.7} instead of {:.7} s", t.codec(), secs(self.end));
            }
        }
        Ok(())
    }
}

/// The result of an editing command, read back from the file it wrote. `frames`: how many
/// frames the output must show; a cut or a join that shows another number (a frame shorter
/// than a tick of the movie clock cannot be given a place on the timeline) is removed and
/// reported as an error instead of a success.
fn result(out: &Path, t0: Instant, frames: Option<usize>, join: Option<JoinCheck>, extra: Value) -> Result<Value> {
    let v = match Video::open(out) {
        Ok(v) => v,
        Err(e) => {
            // Never leave a file behind that Retina itself cannot read back.
            let _ = std::fs::remove_file(out);
            return Err(e.context(format!("the output {} could not be read back and was removed", out.display())));
        }
    };
    if let Some(n) = frames.filter(|n| *n != v.frames()) {
        let _ = std::fs::remove_file(out);
        bail!(
            "the output would show {} frames instead of the {n} asked for: readback found a visible frame count mismatch at the edit boundaries. Output removed",
            v.frames()
        );
    }
    let (src, meta) = crate::video::source_of(&v, out);
    let om = Mp4::open(out)?;
    if let Some(check) = join {
        if let Err(e) = check.verify(&om, &v) {
            let _ = std::fs::remove_file(out);
            return Err(e.context("joined timeline failed readback and was removed"));
        }
    }
    let audio = om.audio().map(|a| json!({"codec": a.codec(), "sample_rate": a.entry().sample_rate, "channels": a.entry().channels}));
    // The length of the video on the output's own timeline (its edit list), not the last
    // frame's start plus a nominal frame interval: a cut can end part-way through a frame.
    let timeline = om.tracks.iter().find(|t| t.kind == Kind::Video && !t.edits.is_empty()).and_then(|t| {
        let shown: Vec<(f64, f64)> = segments(t, om.movie_timescale).iter().filter(|s| s.media.is_some()).map(|s| (s.start, s.start + s.dur)).collect();
        let (a, b) = shown.iter().fold((f64::INFINITY, 0.0f64), |(a, b), s| (a.min(s.0), b.max(s.1)));
        (b > a).then_some(b - a)
    });
    let mut m = json!({
        "retina": env!("CARGO_PKG_VERSION"),
        "output": out.canonicalize().unwrap_or(out.to_path_buf()).to_string_lossy(),
        "size_bytes": std::fs::metadata(out).map(|m| m.len()).unwrap_or(0),
        "duration_s": r3(timeline.unwrap_or_else(|| crate::product::duration_s(&src))),
        "frames": src.frames(),
        "width": src.width,
        "height": src.height,
        "fps": (src.fps * 1000.0).round() / 1000.0,
        "codec": meta.codec,
        "rotation_deg": meta.rotation,
        "mirrored": meta.mirrored,
        "audio": audio,
    });
    if let (Some(o), Some(e)) = (m.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
    Ok(m)
}

// ---- trim ----

#[derive(Clone)]
pub struct TrimOpts {
    pub input: PathBuf,
    pub out: PathBuf,
    pub start: f64,
    pub end: Option<f64>,
    /// Start on this frame number (presentation order, the first frame is 0) instead of
    /// `start`.
    pub start_frame: Option<usize>,
    /// Stop before this frame number instead of `end`; the number of frames means the end.
    pub end_frame: Option<usize>,
    /// Start on the key frame at or before `start` (no hidden frames; for players that ignore
    /// edit lists).
    pub snap: bool,
    pub audio: AudioMode,
    /// Copy the whole GOP and hide the pictures before the cut with the edit list, as FFmpeg's
    /// `-c copy` does (lossless and fast; exact in every reader that honours edit lists)
    /// instead of re-encoding the hidden H.264 references (exact in every reader).
    pub edit_list_only: bool,
}

// MOV readers disagree on whether hidden reference pictures at an edit
// boundary are displayable. Emit only selected pictures, in display order.
// One OpenH264 configuration for the whole track (Baseline slices must never
// be decoded with the input's SPS/PPS; `smart_avc` puts each in band
// instead). Keep the original VFR clock, pixel aspect ratio and matrix: the
// pictures are coded unrotated and the matrix turns them, as in the source.
fn render_avc(ranges: &[(&Path, std::ops::Range<usize>)], pts: &[f64], end: u64, clock: u32) -> Result<OutTrack> {
    let mut writer = None;
    let mut orientation = (0, false);
    let mut next = 0;
    for (path, range) in ranges {
        let mut v = Video::open(path)?;
        let sar = video_track(&v.mp4)?.1.entry().pixel_aspect();
        // Keep the original display matrix so a cut still joins its source.
        orientation = (v.rotation, v.mirror);
        v.rotation = 0;
        v.mirror = false;
        let (w, h) = (v.info.width as usize, v.info.height as usize);
        if writer.is_none() {
            let mut enc = H264Writer::new(w, h, 30., &EncodeOpts { qp: 16, keyint: 60, screen: false, bt709: v.info.matrix == 1 })?;
            // Keep the display shape: the same sample aspect ratio, coded size and matrix.
            enc.set_sar(sar);
            writer = Some(enc);
        }
        let enc = writer.as_mut().unwrap();
        let mut status = Ok(());
        let want: Vec<_> = range.clone().collect();
        v.decode(
            &want,
            w * h * 3,
            |_, p| frame::yuv420(p, v.info.full_range, w, h),
            |_, y| {
                if status.is_ok() {
                    status = enc.push(&y);
                    next += 1;
                }
            },
        )?;
        status?;
    }
    if next != pts.len() {
        bail!("could only decode {next} of {} selected pictures", pts.len());
    }
    let mut track = writer.context("no video clips")?.into_track()?;
    track.timescale = clock;
    let at = |t: f64| if clock == MOVIE_TIMESCALE { ticks(t) } else { (t * clock as f64).round() as u64 };
    let mut pos = 0;
    for (i, sample) in track.samples.iter_mut().enumerate() {
        let stop = pts.get(i + 1).map_or_else(|| at(secs(end)).max(pos + 1), |&t| at(t));
        if stop <= pos {
            bail!("selected pictures are too close together for the movie clock");
        }
        sample.duration = (stop - pos).try_into().context("video interval too long")?;
        pos = stop;
    }
    (track.rotation, track.mirror) = orientation;
    if end > 0 {
        track.edits = vec![(end, 0)];
    }
    Ok(track)
}

/// Pictures `display` (display indices of `path`) encoded with OpenH264 at the source's coded
/// size, sample aspect ratio and colour matrix: SPS, PPS and the coded pictures (untimed).
fn encode_pictures(path: &Path, display: &[usize], sar: (u32, u32)) -> Result<(Vec<u8>, Vec<u8>, Vec<OutSample>)> {
    let mut v = Video::open(path)?;
    v.rotation = 0;
    v.mirror = false;
    let (w, h) = (v.info.width as usize, v.info.height as usize);
    let mut enc = H264Writer::new(w, h, 30., &EncodeOpts { qp: 16, keyint: 60, screen: false, bt709: v.info.matrix == 1 })?;
    enc.set_sar(sar);
    let mut status = Ok(());
    let mut n = 0;
    v.decode(
        display,
        w * h * 3,
        |_, p| frame::yuv420(p, v.info.full_range, w, h),
        |_, y| {
            if status.is_ok() {
                status = enc.push(&y);
                n += 1;
            }
        },
    )?;
    status?;
    if n != display.len() {
        bail!("could only decode {n} of {} selected pictures", display.len());
    }
    enc.into_parts()
}

/// `data` (4-byte NAL lengths) preceded by parameter sets.
fn with_parameter_sets(sets: &[&[u8]], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + sets.iter().map(|s| s.len() + 4).sum::<usize>());
    for s in sets {
        out.extend_from_slice(&(s.len() as u32).to_be_bytes());
        out.extend_from_slice(s);
    }
    out.extend_from_slice(data);
    out
}

/// Give every key frame of every clip of a join its clip's parameter sets (unless it carries
/// some already), so one `avc3` track can hold clips encoded with different ones.
fn spliced_parameter_sets(mp4s: &[Mp4], samples: &mut [OutSample], starts: &[usize]) -> Result<()> {
    for (k, m) in mp4s.iter().enumerate() {
        let (_, v) = video_track(m)?;
        let cfg = crate::media::h264::parse_avcc(&v.entry().config)?;
        let sets: Vec<&[u8]> = cfg.sps.iter().chain(&cfg.pps).map(|x| x.as_slice()).collect();
        let range = starts[k]..starts.get(k + 1).copied().unwrap_or(samples.len());
        for (out, s) in samples[range].iter_mut().zip(&v.samples) {
            let inband = crate::media::codec::scan_nals(m, s, 4, 1, |h| match h[0] & 31 {
                7 => Some(true),
                1 | 5 => Some(false),
                _ => None,
            })
            .unwrap_or(false);
            if out.sync && !inband {
                let d = with_parameter_sets(&sets, &m.read(s.offset, s.size as usize)?);
                out.size = d.len() as u32;
                out.src = Src::Mem(d);
            }
        }
    }
    Ok(())
}

/// H.264 smart cut. When the pictures of a cut need references it excludes, only the pictures
/// before its first whole GOP and after its last whole GOP are encoded again; the whole GOPs
/// between them are copied packet for packet. One `avc3` track: every key frame carries its
/// own parameter sets, so the encoded (Constrained Baseline) and the copied pictures each
/// decode with theirs. Returns the track, the pictures encoded and the packets copied; `None`
/// when no GOP of the cut is whole or the stream does not allow it (the caller encodes all).
#[allow(clippy::too_many_arguments)]
fn smart_avc(
    m: &Mp4,
    vt: &Track,
    path: &Path,
    pres: &[Option<f64>],
    want: &[(f64, usize)],
    i0: usize,
    (ks, smax): (usize, usize),
    fp: f64,
    end: u64,
    clock: u32,
) -> Result<Option<(OutTrack, usize, usize)>> {
    let Ok(cfg) = crate::media::h264::parse_avcc(&vt.entry().config) else { return Ok(None) };
    if cfg.nal_len != 4 || cfg.sps.is_empty() || cfg.pps.is_empty() || vt.samples.iter().any(|s| s.sdi != 1) {
        return Ok(None);
    }
    let wanted: std::collections::HashSet<usize> = want.iter().map(|w| w.1).collect();
    let entries: Vec<usize> = (ks..=smax).filter(|&i| vt.samples[i].sync && crate::media::codec::is_entry(m, vt, Codec::H264, 4, i)).collect();
    // The GOPs (from a key frame to the next, or to the last packet the cut needs) that the
    // cut shows whole: one contiguous run.
    let mut run: Option<(usize, usize)> = None;
    for (j, &e) in entries.iter().enumerate() {
        let stop = entries.get(j + 1).copied().unwrap_or(smax + 1);
        if (e..stop).all(|i| wanted.contains(&i)) {
            run = match run {
                None => Some((e, stop)),
                Some((a, b)) if b == e => Some((a, stop)),
                Some(_) => return Ok(None),
            };
        }
    }
    let Some((ka, kb)) = run else { return Ok(None) };
    let (lo, hi) = (ka..kb).filter_map(|i| pres[i]).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), p| (l.min(p), h.max(p)));
    let head: Vec<usize> = (0..want.len()).filter(|&k| want[k].1 < ka).collect();
    let tail: Vec<usize> = (0..want.len()).filter(|&k| want[k].1 >= kb).collect();
    // Closed GOPs: what is encoded again is shown before and after what is copied.
    if head.iter().any(|&k| want[k].0 >= lo) || tail.iter().any(|&k| want[k].0 <= hi) || head.len() + tail.len() + (kb - ka) != want.len() {
        return Ok(None);
    }
    let sar = vt.entry().pixel_aspect();
    let at = |t: f64| if clock == MOVIE_TIMESCALE { ticks(t) as i64 } else { (t * clock as f64).round() as i64 };
    // (sample, presentation tick) in decode order.
    let mut out: Vec<(OutSample, i64)> = vec![];
    let mut first_sets: Option<(Vec<u8>, Vec<u8>)> = None;
    let encoded = |part: &[usize], out: &mut Vec<(OutSample, i64)>, first: &mut Option<(Vec<u8>, Vec<u8>)>| -> Result<()> {
        if part.is_empty() {
            return Ok(());
        }
        let display: Vec<usize> = part.iter().map(|&k| i0 + k).collect();
        let (sps, pps, samples) = encode_pictures(path, &display, sar)?;
        for (mut s, &k) in samples.into_iter().zip(part) {
            if s.sync {
                if let Src::Mem(d) = &s.src {
                    let d = with_parameter_sets(&[&sps, &pps], d);
                    s.size = d.len() as u32;
                    s.src = Src::Mem(d);
                }
            }
            out.push((s, at(want[k].0 - fp)));
        }
        first.get_or_insert((sps, pps));
        Ok(())
    };
    encoded(&head, &mut out, &mut first_sets)?;
    let sets: Vec<&[u8]> = cfg.sps.iter().chain(&cfg.pps).map(|v| v.as_slice()).collect();
    let heads = out.len();
    for i in ka..kb {
        let s = &vt.samples[i];
        let Some(p) = pres[i] else { return Ok(None) };
        let (size, src) = if s.sync
            && !crate::media::codec::scan_nals(m, s, 4, 1, |h| match h[0] & 31 {
                7 => Some(true),
                1 | 5 => Some(false),
                _ => None,
            })
            .unwrap_or(false)
        {
            let d = with_parameter_sets(&sets, &m.read(s.offset, s.size as usize)?);
            (d.len() as u32, Src::Mem(d))
        } else {
            // Not a key frame, or one that carries its parameter sets already (an `avc3` input).
            (s.size, Src::File(0, s.offset))
        };
        out.push((OutSample { src, size, duration: 0, cto: 0, sync: s.sync }, at(p - fp)));
    }
    first_sets.get_or_insert_with(|| (cfg.sps[0].clone(), cfg.pps[0].clone()));
    encoded(&tail, &mut out, &mut first_sets)?;
    // Decode times. The copied run keeps its own, so its reordering delay `r` (the key
    // frame's composition offset) is the track's: the encoded pictures decode `r` ahead of
    // their presentation, the copied ones as in the source.
    let scale = clock as f64 / vt.timescale.max(1) as f64;
    let src = |i: usize| ((vt.samples[i].dts - vt.samples[ka].dts) as f64 * scale).round() as i64;
    let r = (((vt.samples[ka].cts - vt.samples[ka].dts) as f64 * scale).round() as i64).max(0);
    let base = out[heads].1 - r;
    let mut dts = Vec::with_capacity(out.len());
    for (k, o) in out.iter().enumerate() {
        let d = if k < heads {
            o.1 - r
        } else if k < heads + (kb - ka) {
            base + src(ka + k - heads)
        } else {
            (o.1 - r).max(dts.last().map_or(i64::MIN, |l| l + 1))
        };
        if dts.last().is_some_and(|&l| d <= l) {
            return Ok(None);
        }
        dts.push(d);
    }
    let lead = out.iter().zip(&dts).map(|(o, &d)| d - o.1).max().unwrap_or(0).max(0);
    let first = dts[0];
    // Composition time = presentation + `delay` on the media clock.
    let delay = lead - first;
    let stop = if clock == MOVIE_TIMESCALE { end as i64 } else { (secs(end) * clock as f64).round() as i64 };
    let n = out.len();
    let mut samples = Vec::with_capacity(n);
    for (i, (mut s, t)) in out.into_iter().enumerate() {
        let next = if i + 1 < n { dts[i + 1] - first } else { (stop + delay).max(dts[i] - first + 1) };
        s.duration = u32::try_from(next - (dts[i] - first)).context("video interval too long")?;
        s.cto = t + lead - dts[i];
        samples.push(s);
    }
    let (sps, pps) = first_sets.unwrap();
    let e = vt.entry();
    let track = OutTrack {
        kind: Kind::Video,
        timescale: clock,
        entry: mux::avc_entry(b"avc3", e.width as u32, e.height as u32, &sps, &pps, sar),
        samples,
        edits: vec![(end, delay)],
        width: e.display_width(),
        height: e.height as u32,
        rotation: vt.rotation,
        mirror: vt.mirror,
        language: vt.language,
    };
    Ok(Some((track, head.len() + tail.len(), kb - ka)))
}

pub fn trim(o: &TrimOpts) -> Result<Value> {
    whole(&o.out, &[&o.input], |out| trim_to(&TrimOpts { out, ..o.clone() }))
}

fn trim_to(o: &TrimOpts) -> Result<Value> {
    let t0 = Instant::now();
    check_output(&o.out, &[&o.input])?;
    let m = Mp4::open(&o.input)?;
    let (_, vt) = video_track(&m)?;
    let pres = presentation(vt, m.movie_timescale);
    let mut vis: Vec<(f64, usize)> = pres.iter().enumerate().filter_map(|(i, p)| p.map(|p| (p, i))).collect();
    vis.sort_by(|a, b| a.0.total_cmp(&b.0));
    if vis.is_empty() {
        bail!("{} has no video frames", o.input.display());
    }
    let first_t = vis[0].0;
    let last_end = crate::video::presentation_end(vt, m.movie_timescale, vis.last().unwrap().0);
    // Frame numbers are turned into the exact times of those frames.
    let n = vis.len();
    if o.start_frame.is_some_and(|f| f >= n) || o.end_frame.is_some_and(|f| f > n || f <= o.start_frame.unwrap_or(0)) {
        bail!("--start-frame must be before --end-frame, both within the {n} frames of the video (the end is excluded, so at most {n})");
    }
    let start = o.start_frame.map_or(o.start, |f| vis[f].0 - first_t);
    let end = match o.end_frame {
        Some(f) => vis.get(f).map_or(f64::INFINITY, |v| v.0 - first_t),
        None => o.end.unwrap_or(f64::INFINITY),
    };
    let has_end = end.is_finite() || o.end.is_some();
    // Written so that NaN fails too.
    if !(start >= 0.0 && start.is_finite() && end > start) {
        bail!("--start must be >= 0 and before --end");
    }
    // Copying starts where a decoder can start: an open-GOP key frame is not enough (its
    // leading B-frames or RASL pictures would be lost).
    let codec = Codec::of(vt.codec()).ok_or_else(|| Unsupported { what: "video", detected: vt.codec().to_string(), path: o.input.clone() })?;
    let nal_len = crate::media::codec::probe(&m, vt, codec)?.nal_len;
    let entry_before = |s: usize| (0..=s).rev().find(|&i| vt.samples[i].sync && crate::media::codec::is_entry(&m, vt, codec, nal_len, i)).unwrap_or(0);
    let mut a = first_t + start;
    let b = (first_t + end).min(last_end + 1e-9);
    let eps = 1e-6;
    // Times are printed to the millisecond: a boundary within half a millisecond of a frame's
    // start means that frame, so a printed start_s / end_s cuts the frames it describes.
    // Frame numbers select by index and do not depend on the spacing of the frames.
    let snap = crate::product::TIME_SNAP_S;
    let mut i0 = o.start_frame.unwrap_or_else(|| vis.partition_point(|v| v.0 < a - snap - eps));
    let i1 = match o.end_frame {
        Some(f) => f.min(n),
        None if b >= last_end => n,
        None => vis.partition_point(|v| v.0 < b - snap - eps),
    };
    if i0 >= i1 {
        bail!("no frame between {:.3} s and {:.3} s (the video lasts {:.3} s)", start, end.min(last_end - first_t), last_end - first_t);
    }
    let mut want: Vec<(f64, usize)> = vis[i0..i1].to_vec();
    if o.snap {
        let smin = want.iter().map(|w| w.1).min().unwrap();
        let ks = entry_before(smin);
        if let Some(&(p, _)) = vis.iter().find(|v| v.1 == ks) {
            a = p.min(a);
        }
        i0 = i0.min(vis.partition_point(|v| v.0 < a - eps));
        want = vis[i0..i1].to_vec();
    }
    let smax = want.iter().map(|w| w.1).max().unwrap();
    let ks = entry_before(want.iter().map(|w| w.1).min().unwrap());
    let (fp, fs) = want[0];
    let (lp, _) = *want.last().unwrap();
    // The last picture holds until the next distinct presentation. Its decode
    // delta can belong to a different frame. Never run past the requested end, the next
    // frame the source shows or the end of the source edit that shows it: past any of these
    // the rebuilt edit list would show something else, such as a frame copied only as decoder
    // pre-roll. It keeps at least a tick, the edit list's unit, so it is not lost.
    let next_shown = vis.get(vis.partition_point(|v| v.0 <= lp)).map_or(f64::INFINITY, |v| v.0);
    let edit_end = if vt.edits.is_empty() {
        f64::INFINITY
    } else {
        segments(vt, m.movie_timescale).iter().find(|sg| lp >= sg.start - eps && lp < sg.start + sg.dur - eps).map_or(f64::INFINITY, |sg| sg.start + sg.dur)
    };
    let asked_end = if !has_end {
        f64::INFINITY
    } else if (first_t + end - next_shown).abs() <= snap + eps {
        next_shown
    } else {
        (first_t + end).max(lp + 1.0 / MOVIE_TIMESCALE as f64)
    };
    let req_seg = last_end.min(next_shown).min(edit_end).min(asked_end) - fp;
    // Preserve finer sub-tick inputs for the readback guard.
    let vts = if vt.timescale > MOVIE_TIMESCALE
        || vt.samples[ks..=smax].iter().any(|s| s.duration as u64 * MOVIE_TIMESCALE as u64 > u32::MAX as u64 * vt.timescale as u64)
    {
        vt.timescale
    } else {
        MOVIE_TIMESCALE
    };
    let scale = vts as f64 / vt.timescale as f64;
    let mut vsamples = copy_samples(vt, ks..smax + 1, 0, scale);
    let bias = lift_cts(&mut vsamples);
    let mut raw_vedits: Vec<(u64, Option<i64>)> = vec![];
    let covered =
        if !vt.edits.is_empty() { video_piece_edits(vt, m.movie_timescale, &pres, fp, req_seg, &vsamples, ks, scale, 0, &mut 0., &mut raw_vedits) } else { 0 };
    // The length of the cut in ticks of the movie clock: the picture and the sound are both
    // cut to it, so neither is rounded on its own.
    let (seg_ticks, vedits) = if covered > 0 {
        (covered, raw_vedits.into_iter().map(|(d, mt)| (d, mt.map(|t| t.max(0)).unwrap_or(-1))).collect())
    } else {
        let dts0 = vt.samples[ks].dts;
        let media_first = (((vt.samples[fs].cts - dts0) as f64 * scale).round() as i64 + bias).max(0);
        (ticks(req_seg), vec![(ticks(req_seg), media_first)])
    };
    // Cutting in decode order can drop the packet carrying a retained
    // picture's long delta. Extend only the last decode interval (no CTS
    // moves), covering both the decode span and the edited media endpoint.
    let end = vedits.iter().filter(|(_, mt)| *mt >= 0).map(|&(d, mt)| mt + (secs(d) * vts as f64).round() as i64).max().unwrap_or(0);
    let mut decode = 0i64;
    let mut first = i64::MAX;
    let mut available = i64::MIN;
    for packet in &vsamples {
        first = first.min(decode + packet.cto);
        decode += packet.duration as i64;
        available = available.max(decode + packet.cto);
    }
    let tail = vsamples.last_mut().unwrap();
    let mut missing = end - first - decode;
    if available < end {
        missing = missing.max(end - (decode + tail.cto));
    }
    if missing > 0 {
        tail.duration = u32::try_from(tail.duration as i64 + missing).context("video interval too long at cut")?;
    }
    let seg = secs(seg_ticks);
    let hidden = (smax + 1 - ks) - want.len();
    let render = hidden > 0 && vt.codec() == "h264" && !o.edit_list_only;
    let smart = if render { smart_avc(&m, vt, &o.input, &pres, &want, i0, (ks, smax), fp, seg_ticks, vts)? } else { None };
    let (reencoded_frames, copied) = match &smart {
        Some((_, r, c)) => (*r, *c),
        None if render => (want.len(), 0),
        None => (0, smax + 1 - ks),
    };
    let mut tracks = vec![if let Some((t, _, _)) = smart {
        t
    } else if render {
        let pts: Vec<_> = want.iter().map(|&(t, _)| t - fp).collect();
        render_avc(&[(&o.input, i0..i1)], &pts, seg_ticks, vts)?
    } else {
        out_track(vt, vsamples, vedits, vts)?
    }];
    let video_mode = if !render {
        "copied"
    } else if copied > 0 {
        "smart"
    } else {
        "reencoded"
    };

    // The cut starts on the first frame shown, `fp`, which is later than the requested `a`
    // when `a` falls between frames (by up to a frame interval, more on a variable frame rate
    // recording). The picture, the sound and the reported times all start there.
    // Audio: the sound of [fp, fp + seg), copied when that is the whole source track,
    // otherwise decoded to exact samples and written once (see `build_audio`).
    let mut audio_note = "none";
    let mut notes: Vec<String> = vec![];
    if render {
        notes.push(if copied > 0 {
            format!("H.264 smart cut: {reencoded_frames} pictures at the edges re-encoded to exclude hidden reference pictures, {copied} copied")
        } else {
            "H.264 re-encoded to exclude hidden reference pictures.".into()
        });
    }
    if let Some(at) = m.audio() {
        let part = Part { sound: Sound::Track { m: &m, t: at, input: 0, from: fp }, start: 0, len: seg_ticks };
        if let Some((t, mode)) = build_audio(vec![part], seg_ticks, o.audio, 128_000, false, "--audio opus", &mut notes)? {
            tracks.push(t);
            audio_note = mode;
        }
    }
    mux::write(&o.out, &tracks, &[&m])?;
    let mut extra = json!({
        "start_s": r3(fp - first_t), "end_s": r3(fp - first_t + seg), "frame_range": [i0, i1],
        "copied_packets": copied, "reencoded_frames": reencoded_frames,
        "hidden_lead_frames": if render { 0 } else { hidden },
        "audio_mode": audio_note, "reencoded": render, "video_mode": video_mode
    });
    if !notes.is_empty() {
        extra["notes"] = json!(notes);
    }
    result(&o.out, t0, Some(want.len()), None, extra)
}

// One PCM sample entry per block, with no decoder priming or overlap.
fn pcm_track(p: &audio::Pcm, len: u64) -> OutTrack {
    let samples = p
        .samples
        .chunks(1024 * p.channels)
        .map(|block| {
            // The 16-bit scale FLAC uses: 16-bit sources come back exactly.
            let data: Vec<_> = block.iter().flat_map(|&x| ((x as f64 * 32768.).round().clamp(-32768., 32767.) as i16).to_le_bytes()).collect();
            OutSample { size: data.len() as u32, src: Src::Mem(data), duration: (block.len() / p.channels) as u32, cto: 0, sync: true }
        })
        .collect();
    OutTrack {
        kind: Kind::Audio,
        timescale: p.rate,
        entry: mux::audio_entry(b"ipcm", p.channels as u16, p.rate, 16, &[(b"pcmC", &[0, 0, 0, 0, 1, 16])]),
        samples,
        edits: vec![(len, 0)],
        width: 0,
        height: 0,
        rotation: 0,
        mirror: false,
        language: *b"und",
    }
}

// ---- concat ----

#[derive(Clone)]
pub struct ConcatOpts {
    pub inputs: Vec<PathBuf>,
    pub audio: AudioMode,
    pub out: PathBuf,
}

/// Concatenation: video packets copied when the clips allow it (H.264 with different parameter
/// sets as one `avc3` track), the sound written once on one timeline. Each clip keeps its own
/// edit list (multi-segment ones included), so trimmed clips join frame-exactly.
pub fn concat(o: &ConcatOpts) -> Result<Value> {
    whole(&o.out, &o.inputs.iter().map(|p| p.as_path()).collect::<Vec<_>>(), |out| concat_to(&ConcatOpts { out, ..o.clone() }))
}

fn concat_to(o: &ConcatOpts) -> Result<Value> {
    let t0 = Instant::now();
    if o.inputs.len() < 2 {
        bail!("concat needs at least two clips");
    }
    check_output(&o.out, &o.inputs.iter().map(|p| p.as_path()).collect::<Vec<_>>())?;
    let mp4s: Vec<Mp4> = o.inputs.iter().map(|p| Mp4::open(p)).collect::<Result<_>>()?;
    let (_, v0) = video_track(&mp4s[0])?;
    // Readers can round each edit independently to whole media ticks.
    // Match the movie clock even for homogeneous coarse inputs.
    let vts = MOVIE_TIMESCALE;
    let mut notes: Vec<String> = vec![];
    let mut render = false;
    // H.264 clips with other parameter sets are copied into one `avc3` track, each key frame
    // carrying its clip's parameter sets.
    let mut splice = false;
    for (k, m) in mp4s.iter().enumerate().skip(1) {
        let (_, v) = video_track(m)?;
        let size = |t: &Track| (t.entry().width, t.entry().height);
        let differs = if v.codec() != v0.codec() {
            Some("codec")
        } else if size(v) != size(v0) {
            Some("frame size")
        } else if v.entry().pixel_aspect() != v0.entry().pixel_aspect() {
            Some("pixel aspect ratio")
        } else if stream_config(v) != stream_config(v0) {
            if v.codec() == "h264" {
                splice = true;
                None
            } else {
                Some("codec configuration (profile, bit depth or parameter sets)")
            }
        } else {
            None
        };
        if differs == Some("pixel aspect ratio") {
            let (a, b) = (v0.entry().pixel_aspect(), v.entry().pixel_aspect());
            let shown = |t: &Track| format!("{}x{}", t.entry().display_width(), t.entry().height);
            bail!(
                "clip {} ({}) has a pixel aspect ratio of {}:{} (displayed {}) and clip 1 ({}) {}:{} (displayed {}): one track has one pixel shape. Convert both to one square-pixel size, e.g. `retina convert <clip> --width {} --height {}` for each, then join",
                k + 1,
                m.path.display(),
                b.0,
                b.1,
                shown(v),
                o.inputs[0].display(),
                a.0,
                a.1,
                shown(v0),
                even(v0.entry().display_width() as f64),
                even(v0.entry().height as f64)
            );
        }
        if let Some(what) = differs {
            bail!(
                "clip {} ({}) has different video parameters ({} {}x{}) from clip 1 ({} {}x{}): the {what} differs; make them match with `retina convert` first",
                k + 1,
                m.path.display(),
                v.codec(),
                v.entry().width,
                v.entry().height,
                v0.codec(),
                v0.entry().width,
                v0.entry().height
            );
        }
        if (v.rotation, v.mirror) != (v0.rotation, v0.mirror) {
            let name = |r: i32, m: bool| format!("{r}°{}", if m { " mirrored" } else { "" });
            bail!(
                "clip {} ({}) is turned {} and clip 1 {}: one output track has one orientation, so part of it would play sideways; make them match with `retina convert` first (it writes upright frames)",
                k + 1,
                m.path.display(),
                name(v.rotation, v.mirror),
                name(v0.rotation, v0.mirror)
            );
        }
    }
    // The picture first. Every clip takes a whole number of ticks of the movie clock, and the
    // sound below is laid on the same running count: the two tracks cannot drift apart,
    // however many clips are joined.
    let mut vsamples: Vec<OutSample> = vec![];
    // Where each clip's packets start in `vsamples`.
    let mut clip_starts = vec![];
    let mut delay = 0;
    let mut composition_end = i64::MIN;
    let mut residual = 0.;
    let mut vedits: Vec<(u64, Option<i64>)> = vec![];
    let mut voff = 0i64;
    // Per clip: where its first frame is on its own timeline, and its start and length on
    // the output's, in ticks.
    let mut spans: Vec<(f64, u64, u64)> = vec![];
    let mut total = 0u64;
    let mut expected_pts = Vec::new();
    let mut ranges = Vec::new();
    for (k, m) in mp4s.iter().enumerate() {
        let (_, v) = video_track(m)?;
        let scale = vts as f64 / v.timescale as f64;
        let pres = presentation(v, m.movie_timescale);
        let vis: Vec<usize> = (0..v.samples.len()).filter(|&i| pres[i].is_some()).collect();
        render |= v.codec() == "h264" && vis.len() != v.samples.len();
        ranges.push((m.path.as_path(), 0..vis.len()));
        let (pmin, last) = vis.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &i| {
            let p = pres[i].unwrap();
            (lo.min(p), hi.max(p))
        });
        let first = *vis.iter().min_by(|a, b| pres[**a].unwrap().total_cmp(&pres[**b].unwrap())).ok_or_else(|| anyhow!("clip {} has no frames", k + 1))?;
        let dts0 = v.samples[0].dts;
        let req_dur = crate::video::presentation_end(v, m.movie_timescale, last) - pmin;
        let mut s = copy_samples(v, 0..v.samples.len(), k, scale);
        // Round visible positions once on the cumulative presentation clock.
        // Rounding a source CTS and subtracting a rounded edit origin can
        // otherwise compound the fractional tick carried from the last clip.
        if v.edits.len() <= 1 && scale.fract() != 0. {
            let anchor = ((v.samples[first].cts - dts0) as f64 * scale).round() as i64;
            let mut dts = 0;
            for (packet, pt) in s.iter_mut().zip(&pres) {
                if let Some(pt) = pt {
                    packet.cto = anchor + ticks(residual + pt - pmin) as i64 - dts;
                }
                dts += packet.duration as i64;
            }
        }
        if v.samples.iter().any(|x| (x.duration as f64 * scale).round() > u32::MAX as f64) {
            bail!("clip {} has a frame too long for the joined video clock", k + 1);
        }
        // Decode order can end before a hidden forward reference, or the
        // next clip can have a shorter reorder delay. Extend the decode
        // interval at the seam so even hidden CTS stay outside other edits.
        let mut decode = 0i64;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        // MOV readers restart DTS at the first included packet in decode
        // order and remove a single track-wide presentation delay. The first
        // displayed picture can decode later, especially after a VFR hold.
        // Align these anchors to zero, then restore one common delay below.
        let (mut first_dts, mut first_cts) = (0, 0);
        for (i, packet) in s.iter().enumerate() {
            let cts = decode + packet.cto;
            if i == vis[0] {
                first_dts = decode;
            }
            if i == first {
                first_cts = cts;
            }
            lo = lo.min(cts);
            hi = hi.max(cts + packet.duration as i64);
            decode += packet.duration as i64;
        }
        let shift = first_dts - first_cts;
        delay = delay.max(-shift);
        for packet in &mut s {
            packet.cto += shift;
        }
        hi += shift;
        if voff + lo + shift < composition_end {
            let pad = composition_end - (voff + lo + shift);
            let last = vsamples.last_mut().unwrap();
            last.duration = u32::try_from(last.duration as i64 + pad).context("video decode interval too long at join")?;
            voff += pad;
        }
        let edit_start = vedits.len();
        let mut len =
            if !v.edits.is_empty() { video_piece_edits(v, m.movie_timescale, &pres, pmin, req_dur, &s, 0, scale, voff, &mut residual, &mut vedits) } else { 0 };
        if len == 0 {
            let media_first = voff + shift + (((v.samples[first].cts - dts0) as f64) * scale).round() as i64;
            let exact = residual + req_dur;
            len = ticks(exact);
            residual = (exact - secs(len)).max(0.);
            vedits.push((len, Some(media_first)));
        }
        composition_end = voff + hi;
        for &(d, mt) in &vedits[edit_start..] {
            if let Some(mt) = mt {
                composition_end = composition_end.max(mt + d as i64);
            }
        }
        // Rescaling can round the last visible CTS down and leave the
        // packet endpoint one tick short. A subsequent edit must not
        // truncate the declared span back to that packet boundary.
        let missing = composition_end - (voff + hi);
        if missing > 0 {
            let last = s.last_mut().unwrap();
            let extra = missing + hi - (decode + last.cto);
            last.duration = u32::try_from(last.duration as i64 + extra).context("video tail too long at join")?;
            decode += extra;
        }
        voff += decode;
        clip_starts.push(vsamples.len());
        vsamples.extend(s);
        spans.push((pmin, total, len));
        expected_pts.extend(vis.iter().map(|&i| secs(total) + pres[i].unwrap() - pmin));
        total += len;
    }
    for packet in &mut vsamples {
        packet.cto += delay;
    }
    let bias = delay + lift_cts(&mut vsamples);
    let vedits: Vec<(u64, i64)> = vedits.into_iter().map(|(d, mt)| (d, mt.map(|t| (t + bias).max(0)).unwrap_or(-1))).collect();
    expected_pts.sort_by(f64::total_cmp);
    // A clip that carries parameter sets in its samples (`avc3`) can leave them active for
    // the next clip: every clip then states its own.
    splice |= v0.codec() == "h264" && mp4s.iter().any(|m| video_track(m).is_ok_and(|(_, v)| v.entry().fourcc == *b"avc3"));
    // Splicing needs every clip to start on an IDR picture, with 4-byte NAL lengths.
    if splice && !render {
        let ok = mp4s.iter().all(|m| {
            let Ok((_, v)) = video_track(m) else { return false };
            crate::media::h264::parse_avcc(&v.entry().config).is_ok_and(|c| c.nal_len == 4 && !c.sps.is_empty() && !c.pps.is_empty())
                && v.samples.iter().all(|s| s.sdi == 1)
                && v.samples.first().is_some_and(|s| crate::media::decode::idr_at(m, s, 4))
        });
        if ok {
            spliced_parameter_sets(&mp4s, &mut vsamples, &clip_starts)?;
            notes.push("H.264 clips with different parameter sets joined without re-encoding: each key frame carries its own (avc3)".into());
        } else {
            render = true;
        }
    }
    let mut tracks = vec![if render {
        notes.push("H.264 re-encoded to remove hidden pictures or reconcile different parameter sets.".into());
        render_avc(&ranges, &expected_pts, total, vts)?
    } else {
        let mut t = out_track(v0, vsamples, vedits, vts)?;
        if splice {
            t.entry[4..8].copy_from_slice(b"avc3");
        }
        t
    }];

    // The sound: every clip's audio decoded onto one sample timeline (silence for clips
    // without sound) and written once; see `build_audio`.
    let with_audio = mp4s.iter().filter(|m| m.audio().is_some()).count();
    if with_audio > 0 && with_audio < mp4s.len() {
        let silent: Vec<String> = (0..mp4s.len()).filter(|&k| mp4s[k].audio().is_none()).map(|k| (k + 1).to_string()).collect();
        notes.push(format!(
            "{} {} no audio track: silent in the output for {} length",
            if silent.len() == 1 { "clip" } else { "clips" },
            silent.join(", ") + if silent.len() == 1 { " has" } else { " have" },
            if silent.len() == 1 { "its" } else { "their" }
        ));
    }
    let mut audio_mode = "none";
    if with_audio > 0 {
        let parts = mp4s
            .iter()
            .zip(&spans)
            .enumerate()
            .map(|(k, (m, &(pmin, start, len)))| Part { sound: m.audio().map_or(Sound::Silent, |t| Sound::Track { m, t, input: k, from: pmin }), start, len })
            .collect();
        match build_audio(parts, total, o.audio, 128_000, true, "--audio opus", &mut notes)? {
            Some((t, mode)) => {
                tracks.push(t);
                audio_mode = mode;
            }
            None => notes.push("the clips have audio tracks but no sound within their video".into()),
        }
    }
    let refs: Vec<&Mp4> = mp4s.iter().collect();
    mux::write(&o.out, &tracks, &refs)?;
    result(
        &o.out,
        t0,
        Some(expected_pts.len()),
        Some(JoinCheck { pts: expected_pts, end: total, audio: tracks.len() > 1, copied_audio: o.audio == AudioMode::Copy }),
        json!({"clips": o.inputs.len(), "expected_duration_s": r3(secs(total)), "audio_mode": audio_mode, "reencoded": render, "video_mode": if render { "reencoded" } else { "copied" }, "notes": notes}),
    )
}

// ---- mux ----

#[derive(Clone)]
pub struct MuxOpts {
    pub video: PathBuf,
    pub audio: Option<PathBuf>,
    pub strip_audio: bool,
    pub out: PathBuf,
    /// Opus bit rate when the audio is encoded to Opus.
    pub bitrate: i32,
    pub audio_mode: AudioMode,
    /// Keep the whole audio track even past the video's end (FFmpeg's `-c copy` mux); by
    /// default it is cut at the video's end.
    pub whole_audio: bool,
    /// File metadata (-metadata), written as `mdta` keys when `mdta` (-movflags use_metadata_tags).
    pub metadata: Vec<(String, String)>,
    pub mdta: bool,
}

/// Replace, add or remove the audio of a video. The video packets are copied. The audio is
/// cut to the length of the video: an MP4/MOV/M4A track that fits whole is copied, anything
/// else is decoded and written once as FLAC (or as `audio_mode` asks).
pub fn mux_cmd(o: &MuxOpts) -> Result<Value> {
    whole(&o.out, &std::iter::once(o.video.as_path()).chain(o.audio.as_deref()).collect::<Vec<_>>(), |out| mux_cmd_to(&MuxOpts { out, ..o.clone() }))
}

fn mux_cmd_to(o: &MuxOpts) -> Result<Value> {
    let t0 = Instant::now();
    if o.audio.is_none() && !o.strip_audio {
        bail!("nothing to do: pass --audio <file> to add or replace the audio, or --strip-audio");
    }
    if o.audio.is_some() && o.strip_audio {
        bail!("--audio and --strip-audio exclude each other");
    }
    let mut ins: Vec<&Path> = vec![&o.video];
    if let Some(a) = &o.audio {
        ins.push(a);
    }
    check_output(&o.out, &ins)?;
    let vm = Mp4::open(&o.video)?;
    let (_, vt) = video_track(&vm)?;
    let (vtrack, vdur) = video_whole(&vm, vt, 0)?;
    let mut tracks = vec![vtrack];
    let mut mode = "none";
    let mut notes: Vec<String> = vec![];
    let mut audio_src_s = None;
    // MP4, MOV and Matroska are read natively; other audio files (WAV, MP3, FLAC, OGG)
    // through their own readers, from their time 0.
    let mut am: Option<Mp4> = None;
    let mut decoded: Option<audio::Pcm> = None;
    if let Some(ap) = &o.audio {
        match Mp4::open(ap) {
            Ok(m) => am = Some(m),
            Err(e) if e.downcast_ref::<Unsupported>().is_some() => {
                decoded = Some(audio::decode_file(ap)?.ok_or_else(|| anyhow!("{} has no audio", ap.display()))?);
            }
            Err(e) => return Err(e),
        }
    }
    // The audio's length on the movie clock. A whole file that fits the video ends on the tick
    // at or after its last sample (a floor would lose that sample: 1,001 samples at 44.1 kHz
    // are 16,343.9 ticks); the placement then stops at the frames the file decodes. Audio
    // longer than the video is cut at the video's end.
    let vticks = ticks(vdur);
    let fit = |full_ticks: u64, full: f64| {
        if o.whole_audio {
            full_ticks
        } else if full <= vdur + 0.5 / MOVIE_TIMESCALE as f64 {
            full_ticks.min(vticks)
        } else {
            vticks
        }
    };
    let mut parts = vec![];
    if let Some(am) = &am {
        // From the audio file's own time 0 (its first frame when it has video).
        let at = am.audio().ok_or_else(|| anyhow!("{} has no audio track", am.path.display()))?;
        let from = origin(am);
        let full = sound_len(&pieces(at, am.movie_timescale, from, f64::INFINITY));
        audio_src_s = Some(full);
        // In whole samples where the sound is (no epsilon: at 47,999 Hz one sample is
        // 15.0003 ticks, and rounding that down would lose it).
        let r = at.entry().sample_rate.max(1) as f64;
        let samples = full * r;
        let up = if (samples - samples.round()).abs() < 1e-6 {
            ((samples.round() as u128) * MOVIE_TIMESCALE as u128).div_ceil(r as u128) as u64
        } else {
            (full * MOVIE_TIMESCALE as f64 - 1e-6).ceil().max(0.) as u64
        };
        parts.push(Part { sound: Sound::Track { m: am, t: at, input: 1, from }, start: 0, len: fit(up, full) });
    }
    if let Some(pcm) = decoded {
        let full = pcm.duration_s();
        audio_src_s = Some(full);
        let up = (pcm.frames() as u128 * MOVIE_TIMESCALE as u128).div_ceil(pcm.rate.max(1) as u128) as u64;
        parts.push(Part { sound: Sound::Decoded(pcm), start: 0, len: fit(up, full) });
    }
    if let Some(len) = parts.first().map(|p| p.len) {
        if let Some((t, how)) = build_audio(parts, len, o.audio_mode, o.bitrate, false, "--audio-mode opus", &mut notes)? {
            tracks.push(t);
            mode = how;
        }
    }
    let mut refs: Vec<&Mp4> = vec![&vm];
    refs.extend(am.iter());
    mux::write_with_meta(&o.out, &tracks, &refs, &o.metadata, o.mdta)?;
    let mut extra = json!({"audio_mode": mode, "reencoded_video": false, "video_mode": "copied"});
    if let Some(a) = audio_src_s {
        extra["audio_source_s"] = json!(r3(a));
        if a > vdur + 0.001 {
            notes.insert(0, format!("the audio ({a:.3} s) was cut to the video ({vdur:.3} s)"));
        } else if a + 0.05 < vdur {
            notes.insert(0, format!("the audio ({a:.3} s) ends before the video ({vdur:.3} s)"));
        }
    }
    if !notes.is_empty() {
        extra["notes"] = json!(notes);
    }
    result(&o.out, t0, None, None, extra)
}

// ---- convert / burn (re-encode) ----

#[derive(Clone)]
pub struct ConvertOpts {
    pub input: PathBuf,
    pub out: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub speed: f64,
    pub qp: u8,
    pub no_audio: bool,
    pub audio: AudioMode,
}

/// An overlay drawn on every frame: returns the RGBA patches for the frame at `t` seconds.
pub type Overlay<'a> = dyn Fn(f64, usize, usize) -> Patches + Sync + 'a;

/// Overlay patches: position, size and straight-alpha RGBA pixels.
pub type Patches = Vec<(i64, i64, usize, usize, Vec<u8>)>;

fn even(x: f64) -> usize {
    ((x.round() as usize) & !1).max(16)
}

enum Sink {
    Mp4(H264Writer),
    /// The encoder writes to a new temporary file, renamed over the output when it is complete.
    Gif(gif::Encoder<std::io::BufWriter<std::fs::File>>, Option<(Vec<u8>, f64)>, crate::media::TempFile),
    Webp(WebpAnim),
}

/// Most output frames `convert` and `burn` write (over 2 hours at 60 fps). The frame schedule
/// is built before encoding, so an absurd one (a tiny `--speed`, a damaged frame duration)
/// is refused instead of allocated.
pub const MAX_OUTPUT_FRAMES: usize = 500_000;
/// Output frame rates `convert` accepts. Below 0.1 fps one frame would last minutes: a GIF
/// writes such a frame again every 655 s, and an MP4 timescale would round to 0.
pub const FPS_RANGE: std::ops::RangeInclusive<f64> = 0.1..=240.0;
/// Maximum GIF output frame rate. Every GIF frame delay has a 20 ms (2 cs) floor so players do
/// not clamp shorter delays to 100 ms; rates above 50 fps would silently stretch duration.
pub const GIF_MAX_FPS: f64 = 50.0;

/// An animated WebP being encoded. Owns the libwebp encoder, which `Drop` deletes whether the
/// animation was finished, abandoned on an error, or dropped while unwinding.
pub(crate) struct WebpAnim {
    enc: *mut libwebp_sys::WebPAnimEncoder,
    config: libwebp_sys::WebPConfig,
    w: usize,
    h: usize,
}

impl WebpAnim {
    pub(crate) fn new(w: usize, h: usize, quality: f32) -> Result<WebpAnim> {
        Self::with(w, h, quality, false, 4, 0)
    }

    /// `quality` 0 to 100, lossless or not, `method` 0 (fast) to 6 (small), `loops` (0: for ever).
    pub(crate) fn with(w: usize, h: usize, quality: f32, lossless: bool, method: i32, loops: i32) -> Result<WebpAnim> {
        use libwebp_sys::*;
        let (Ok(wi), Ok(hi)) = (i32::try_from(w), i32::try_from(h)) else { bail!("libwebp: {w}x{h} is too large") };
        let mut config = WebPConfig::new().map_err(|_| anyhow!("libwebp config"))?;
        config.quality = quality;
        config.lossless = lossless as i32;
        config.method = method;
        // SAFETY: `opts` is plain data initialised by WebPAnimEncoderOptionsInitInternal before
        // it is read; the encoder it creates is owned by the returned value (freed in `Drop`).
        unsafe {
            let mut opts: WebPAnimEncoderOptions = std::mem::zeroed();
            if WebPAnimEncoderOptionsInitInternal(&mut opts, WEBP_MUX_ABI_VERSION as i32) == 0 {
                bail!("libwebp: version mismatch");
            }
            opts.anim_params.loop_count = loops;
            let enc = WebPAnimEncoderNewInternal(wi, hi, &opts, WEBP_MUX_ABI_VERSION as i32);
            if enc.is_null() {
                bail!("libwebp: cannot create the animation encoder");
            }
            Ok(WebpAnim { enc, config, w, h })
        }
    }
    /// One RGB picture, or an RGBA one when `alpha`.
    pub(crate) fn add(&mut self, rgb: &[u8], alpha: bool, t_ms: i32) -> Result<()> {
        let n = if alpha { 4 } else { 3 };
        use libwebp_sys::*;
        let need = self.w * self.h * n;
        if rgb.len() < need {
            bail!("libwebp: a {}x{} frame needs {need} bytes, got {}", self.w, self.h, rgb.len());
        }
        // SAFETY: `rgb` holds at least `h` rows of `w * n` bytes (checked above), which is all
        // the import reads with that stride; `pic` is freed on every path, and
        // `self.enc` is a live encoder.
        unsafe {
            let mut pic = WebPPicture::new().map_err(|_| anyhow!("libwebp picture"))?;
            pic.use_argb = 1;
            pic.width = self.w as i32;
            pic.height = self.h as i32;
            let stride = (self.w * n) as i32;
            let read = if alpha { WebPPictureImportRGBA(&mut pic, rgb.as_ptr(), stride) } else { WebPPictureImportRGB(&mut pic, rgb.as_ptr(), stride) };
            if read == 0 {
                WebPPictureFree(&mut pic);
                bail!("libwebp: import failed");
            }
            let ok = WebPAnimEncoderAdd(self.enc, &mut pic, t_ms, &self.config);
            WebPPictureFree(&mut pic);
            if ok == 0 {
                bail!("libwebp: adding a frame failed");
            }
        }
        Ok(())
    }
    pub(crate) fn finish(self, end_ms: i32, path: &Path) -> Result<()> {
        use libwebp_sys::*;
        // SAFETY: `self.enc` is a live encoder; a null frame marks the end of the animation.
        // `data` is filled by WebPAnimEncoderAssemble, read within its size and released with
        // WebPFree. The encoder itself is deleted by `Drop` when `self` goes out of scope.
        unsafe {
            if WebPAnimEncoderAdd(self.enc, std::ptr::null_mut(), end_ms, std::ptr::null()) == 0 {
                bail!("libwebp: closing the animation failed");
            }
            let mut data = WebPData { bytes: std::ptr::null(), size: 0 };
            let ok = WebPAnimEncoderAssemble(self.enc, &mut data);
            let res = if ok == 0 || data.bytes.is_null() {
                Err(anyhow!("libwebp: assembling the animation failed"))
            } else {
                crate::media::write_new(path, std::slice::from_raw_parts(data.bytes, data.size)).with_context(|| format!("write {}", path.display()))
            };
            if !data.bytes.is_null() {
                WebPFree(data.bytes as *mut _);
            }
            res
        }
    }
}

impl Drop for WebpAnim {
    fn drop(&mut self) {
        // SAFETY: `enc` was created by WebPAnimEncoderNewInternal, is never null (checked in
        // `new`) and is deleted only here, once.
        unsafe { libwebp_sys::WebPAnimEncoderDelete(self.enc) }
    }
}

// SAFETY: the encoder is owned exclusively by this value and libwebp keeps no thread-local
// state for it, so moving it to another thread is sound. It is not `Sync`: it is only ever used
// through `&mut self` on one thread at a time.
unsafe impl Send for WebpAnim {}

/// Decode, optionally resample in time and space, draw overlays, encode.
fn reencode(o: &ConvertOpts, overlay: Option<&Overlay>, extra: Value) -> Result<Value> {
    let t0 = Instant::now();
    check_output(&o.out, &[&o.input])?;
    // Written so that NaN fails too.
    if !(o.speed >= 0.05 && o.speed <= 100.0) {
        bail!("--speed must be between 0.05 and 100");
    }
    if o.width == Some(0) || o.height == Some(0) {
        bail!("--width and --height must be at least 1");
    }
    let ext = o.out.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let kind = match ext.as_str() {
        "mp4" | "m4v" | "mov" => "mp4",
        "gif" => "gif",
        "webp" => "webp",
        _ => bail!("the output must end in .mp4, .gif or .webp, got {}", o.out.display()),
    };
    let v = Video::open(&o.input)?;
    let (src, _) = crate::video::source_of(&v, &o.input);
    // The displayed shape: non-square pixels (a pixel aspect ratio) stretch the coded width,
    // which is vertical on screen in a turned track. The output has square pixels.
    let (n, d) = video_track(&v.mp4)?.1.entry().pixel_aspect();
    let stretch = n as f64 / d as f64;
    let (sw, sh) =
        if v.rotation == 90 || v.rotation == 270 { (v.width as f64, v.height as f64 * stretch) } else { (v.width as f64 * stretch, v.height as f64) };
    // Default size: unchanged for MP4, at most 640 px wide for animations.
    let (w, h) = match (o.width, o.height) {
        (Some(w), Some(h)) => (even(w as f64), even(h as f64)),
        (Some(w), None) => (even(w as f64), even(w as f64 * sh / sw)),
        (None, Some(h)) => (even(h as f64 * sw / sh), even(h as f64)),
        (None, None) if kind != "mp4" && sw > 640.0 => (even(640.0), even(640.0 * sh / sw)),
        (None, None) => (even(sw), even(sh)),
    };
    // The same rule as the H.264 encoder's, for every format.
    if w.max(h) > 3840 || w.min(h) > 2160 {
        bail!("output size {w}x{h} is too large (limit 3840x2160, either way round)");
    }
    let max_fps = if kind == "gif" { GIF_MAX_FPS } else { *FPS_RANGE.end() };
    // The source's own rate by default, brought into the range an output can have.
    let fps_out = o.fps.unwrap_or_else(|| (if kind == "mp4" { src.fps } else { src.fps.min(15.0) }).clamp(*FPS_RANGE.start(), max_fps));
    // Written so that NaN fails too.
    if !(*FPS_RANGE.start()..=max_fps).contains(&fps_out) {
        if kind == "gif" && fps_out > GIF_MAX_FPS {
            bail!(
                "--fps for GIF must be between {} and {} (GIF frame delays have a 20 ms floor; use .webp or .mp4 for higher frame rates)",
                FPS_RANGE.start(),
                GIF_MAX_FPS
            );
        }
        bail!("--fps must be between {} and {}", FPS_RANGE.start(), max_fps);
    }
    // Which input frame each output frame shows.
    let p0 = src.pts[0];
    let rel: Vec<f64> = src.pts.iter().map(|p| p - p0).collect();
    let in_dur = crate::fast::time_of(&src, src.frames());
    let out_dur = in_dur / o.speed;
    // Frame times rounded to the millisecond (Matroska) land up to 1 ms off their tick: a
    // small tolerance keeps them on it instead of showing the previous frame twice, and does
    // not add a frame for the rounding at the end.
    let tol = (0.25 / src.fps).min(0.0015);
    let n_out = ((out_dur - tol / o.speed) * fps_out - 1e-6).ceil().max(1.0);
    if !(n_out <= MAX_OUTPUT_FRAMES as f64) {
        bail!(
            "the output would have {n_out:.0} frames ({:.0} s at {fps_out} fps), more than {MAX_OUTPUT_FRAMES}: lower --fps, raise --speed or cut the input first",
            out_dur
        );
    }
    let n_out = n_out as usize;
    // An animated WebP times its frames in milliseconds held in an `i32`.
    if kind == "webp" && n_out as f64 / fps_out * 1000.0 > i32::MAX as f64 {
        bail!("the animation would last {:.0} s, longer than a WebP can time; raise --fps or --speed, or cut the input first", n_out as f64 / fps_out);
    }
    let ticks: Vec<usize> = (0..n_out)
        .map(|k| {
            let t = k as f64 / fps_out * o.speed;
            rel.partition_point(|&p| p <= t + tol + 1e-10).saturating_sub(1)
        })
        .collect();
    let mut want = ticks.clone();
    want.dedup();
    let full = v.info.full_range;
    let matrix = v.info.matrix;
    let bt709 = matrix == 1;
    let mut sink = match kind {
        "mp4" => Sink::Mp4(H264Writer::new(w, h, fps_out, &EncodeOpts { qp: o.qp, keyint: (fps_out * 2.0).round() as u32, screen: false, bt709 })?),
        "gif" => {
            let mut tmp = crate::media::TempFile::new(&o.out).with_context(|| format!("create a temporary file next to {}", o.out.display()))?;
            let f = tmp.file().try_clone()?;
            let mut e = gif::Encoder::new(std::io::BufWriter::new(f), w as u16, h as u16, &[])?;
            e.set_repeat(gif::Repeat::Infinite)?;
            Sink::Gif(e, None, tmp)
        }
        _ => Sink::Webp(WebpAnim::new(w, h, 75.0)?),
    };
    let mut k = 0usize;
    // GIF frames written so far (a long frame is written several times).
    let mut gif_frames = 0usize;
    let mut err: Option<anyhow::Error> = None;
    // Overlays are drawn for the time each output frame is shown, not for the time of the
    // input picture it repeats: a subtitle can start and end while one picture is held (a
    // still screen in a screen recording). Times within the scheduling tolerance of a frame
    // count as that frame's, as for the pictures.
    let at = |k: usize| k as f64 / fps_out * o.speed + tol;
    let ov = |t: f64| -> Patches { overlay.map(|f| f(t, w, h)).unwrap_or_default() };
    let draw = |base: &Yuv, patches: &Patches| -> (Yuv, Option<Vec<u8>>) {
        let mut y = base.clone();
        for (x, yy, ow, oh, rgba) in patches {
            frame::blend_rgba(&mut y, rgba, *ow, *oh, *x, *yy, 1.0, if bt709 { 1 } else { 2 });
        }
        let rgb = (kind != "mp4").then(|| frame::to_rgb(&y.planes(), false, if bt709 { 1 } else { 2 }).data);
        (y, rgb)
    };
    // The first output frame that shows each input picture, and whether later ones show it too
    // (the picture without overlays is then kept, to draw them again if they change).
    let mut first_k = vec![usize::MAX; rel.len()];
    let mut held = vec![false; rel.len()];
    for (k, &d) in ticks.iter().enumerate() {
        if first_k[d] == usize::MAX {
            first_k[d] = k;
        } else {
            held[d] = true;
        }
    }
    // What the previous output frame showed: its input picture and overlays.
    let mut shown: Option<(usize, Patches)> = None;
    let mut redrawn: Option<(Yuv, Option<Vec<u8>>)> = None;
    v.decode(
        &want,
        // A picture, its RGB for an animation, and its copy without overlays when held.
        w * h * 3 / 2 + if kind != "mp4" { w * h * 3 } else { 0 } + if overlay.is_some() { w * h * 3 / 2 } else { 0 },
        |d, p| {
            let base = frame::yuv420(p, full, w, h);
            let patches = ov(at(first_k[d]));
            if patches.is_empty() {
                let rgb = (kind != "mp4").then(|| frame::to_rgb(&base.planes(), false, if bt709 { 1 } else { 2 }).data);
                return (base, rgb, None, patches);
            }
            let (y, rgb) = draw(&base, &patches);
            (y, rgb, held[d].then_some(base), patches)
        },
        |d, (yuv, rgb, base, patches0)| {
            if err.is_some() {
                return;
            }
            redrawn = None;
            while k < n_out && ticks[k] == d {
                let t = k as f64 / fps_out;
                // The overlays of this frame, and whether it differs from the previous one.
                let fresh = if k == first_k[d] {
                    shown = Some((d, patches0.clone()));
                    true
                } else {
                    let patches = ov(at(k));
                    if shown.as_ref().is_some_and(|s| s.0 == d && s.1 == patches) {
                        false
                    } else {
                        // `base` is kept for every held picture that has overlays; one with
                        // none at its first frame is itself the base.
                        redrawn = Some(draw(base.as_ref().unwrap_or(&yuv), &patches));
                        shown = Some((d, patches));
                        true
                    }
                };
                let (yuv, rgb) = match &redrawn {
                    Some((y, r)) => (y, r),
                    None => (&yuv, &rgb),
                };
                let r = match &mut sink {
                    Sink::Mp4(e) => e.push_at(yuv, t),
                    Sink::Gif(e, pending, _) => {
                        // An unchanged frame lengthens the previous one instead.
                        if !fresh {
                            Ok(())
                        } else {
                            let res = match pending.take() {
                                Some((data, start)) => write_gif(e, &data, w, h, start, t, &mut gif_frames),
                                None => Ok(()),
                            };
                            *pending = Some((rgb.clone().unwrap(), t));
                            res
                        }
                    }
                    Sink::Webp(a) => {
                        if fresh {
                            a.add(rgb.as_ref().unwrap(), false, (t * 1000.0).round() as i32)
                        } else {
                            Ok(())
                        }
                    }
                };
                if let Err(e) = r {
                    err = Some(e);
                    return;
                }
                k += 1;
            }
        },
    )?;
    if let Some(e) = err {
        return Err(e);
    }
    // Every scheduled frame must have been encoded. A picture the decoder could not produce
    // (damaged or truncated input) would otherwise stop the schedule there, and the output
    // would be cut short while its audio and length followed the full schedule.
    if k < n_out {
        let d = ticks[k];
        bail!(
            "frame {d} of {} (at {:.3} s) could not be decoded: the input is damaged or truncated there. Nothing was written; cut the input before that point with `retina trim` and convert the cut",
            o.input.display(),
            rel[d]
        );
    }
    // MP4 can express the partial final period exactly. Do not extend the
    // picture beyond the source sound just to fill a CFR grid cell.
    let end = if kind == "mp4" { out_dur } else { n_out as f64 / fps_out };
    let mut audio_mode = "none";
    let mut notes: Vec<String> = vec![];
    match sink {
        Sink::Mp4(e) => {
            let mut extra_tracks = vec![];
            let am = Mp4::open(&o.input)?;
            let mut inputs = vec![];
            if let Some(at) = am.audio() {
                if o.no_audio {
                    notes.push("the audio was left out (--no-audio)".into());
                } else if (o.speed - 1.0).abs() < 1e-9 {
                    // The audio that plays with the first frame on, for as long as the video.
                    let part = Part { sound: Sound::Track { m: &am, t: at, input: 0, from: p0 }, start: 0, len: mux::ticks(end) };
                    match build_audio(vec![part], mux::ticks(end), o.audio, 128_000, false, "--audio opus", &mut notes)? {
                        Some((t, mode)) => {
                            extra_tracks.push(t);
                            audio_mode = mode;
                        }
                        None => notes.push("the audio track has no sound while the video plays".into()),
                    }
                } else {
                    notes.push(format!("the audio was dropped: --speed {} would change its pitch", o.speed));
                }
            }
            inputs.push(am);
            let refs: Vec<&Mp4> = inputs.iter().collect();
            let mut video = e.into_track()?;
            if (MOVIE_TIMESCALE as f64 / fps_out).fract() == 0. {
                video.timescale = MOVIE_TIMESCALE;
                for s in &mut video.samples {
                    s.duration = (MOVIE_TIMESCALE as f64 / fps_out) as u32;
                }
            }
            let before = video.media_duration() - video.samples.last().unwrap().duration as u64;
            // Keep exact half ticks on the upper boundary even if converting
            // from seconds landed a few floating point ulps below the tie.
            let stop = (end * video.timescale as f64 + 1e-8).round() as u64;
            video.samples.last_mut().unwrap().duration = u32::try_from(stop.saturating_sub(before).max(1)).context("converted video tail too long")?;
            extra_tracks.insert(0, video);
            mux::write(&o.out, &extra_tracks, &refs)?;
        }
        Sink::Gif(mut e, pending, tmp) => {
            if let Some((data, start)) = pending {
                write_gif(&mut e, &data, w, h, start, end, &mut gif_frames)?;
            }
            use std::io::Write;
            e.into_inner()?.flush()?;
            tmp.persist(&o.out).with_context(|| format!("write {}", o.out.display()))?;
        }
        Sink::Webp(a) => a.finish((end * 1000.0).round() as i32, &o.out)?,
    }
    let mut extra = extra;
    extra["audio_mode"] = json!(audio_mode);
    extra["reencoded"] = json!(true);
    extra["video_mode"] = json!("reencoded");
    extra["speed"] = json!(o.speed);
    if !notes.is_empty() {
        extra["notes"] = json!(notes);
    }
    if kind == "mp4" {
        result(&o.out, t0, None, None, extra)
    } else {
        let mut m = json!({
            "retina": env!("CARGO_PKG_VERSION"),
            "output": o.out.canonicalize().unwrap_or(o.out.clone()).to_string_lossy(),
            "format": kind,
            "size_bytes": std::fs::metadata(&o.out).map(|m| m.len()).unwrap_or(0),
            "width": w,
            "height": h,
            "fps": fps_out,
            "frames": want.len(),
            "duration_s": r3(end),
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            m[k] = v.clone();
        }
        m["elapsed_ms"] = json!(t0.elapsed().as_millis() as u64);
        Ok(m)
    }
}

/// Write one GIF frame shown from `start` to `end` seconds. `written` counts the frames in the
/// file, which stays within [`MAX_OUTPUT_FRAMES`] whatever the timing asks for.
fn write_gif(e: &mut gif::Encoder<std::io::BufWriter<std::fs::File>>, rgb: &[u8], w: usize, h: usize, start: f64, end: f64, written: &mut usize) -> Result<()> {
    // A GIF delay is at most 655.35 s: a longer frame is written several times.
    let cs = ((end * 100.0).round() - (start * 100.0).round()).max(2.0);
    let copies = (cs / u16::MAX as f64).ceil().max(1.0);
    if !(copies + *written as f64 <= MAX_OUTPUT_FRAMES as f64) {
        bail!("the GIF would hold more than {MAX_OUTPUT_FRAMES} frames: raise --fps or --speed, or cut the input first");
    }
    let mut left = cs as u64;
    let mut f = gif::Frame::from_rgb_speed(w as u16, h as u16, rgb, 10);
    while left > 0 {
        let d = left.min(u16::MAX as u64);
        f.delay = d.max(2) as u16;
        e.write_frame(&f)?;
        *written += 1;
        left -= d;
    }
    Ok(())
}

pub fn convert(o: &ConvertOpts) -> Result<Value> {
    whole(&o.out, &[&o.input], |out| convert_to(&ConvertOpts { out, ..o.clone() }))
}

fn convert_to(o: &ConvertOpts) -> Result<Value> {
    reencode(o, None, json!({}))
}

// ---- burn ----

#[derive(Clone)]
pub struct BurnOpts {
    pub input: PathBuf,
    pub out: PathBuf,
    pub srt: Option<PathBuf>,
    pub watermark: Option<String>,
    /// tl, tr, bl, br or center.
    pub position: String,
    pub opacity: f32,
    pub qp: u8,
    pub audio: AudioMode,
}

#[derive(Clone, Debug)]
pub struct Cue {
    /// The cue's number in its file: its counter line, else its place among the cues.
    pub number: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// The text with its tags (`<i>`, `{\\an8}`).
    pub raw: String,
}

/// A character of a subtitle or text watermark that the bundled font cannot draw.
#[derive(Debug)]
pub struct MissingGlyph {
    pub ch: char,
    /// The cue's number in the file and its start time; none for a watermark.
    pub cue: Option<(usize, f64)>,
    pub text: String,
}

/// The scripts the bundled font (DejaVu Sans Mono) draws, as said in errors and docs.
pub const FONT_SCRIPTS: &str =
    "Latin (not every Vietnamese letter), Greek, Cyrillic, Armenian and Georgian, with common punctuation, currency, arrow, math and box-drawing symbols";

/// Right-to-left scripts (Hebrew, Arabic, Syriac, Thaana, N'Ko and their presentation forms):
/// the font has some of their letters, but text is drawn left to right without shaping, so the
/// words would come out reversed and unjoined.
fn right_to_left(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFE | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

/// Combining marks (a decomposed accent, U+0065 U+0301) and the scripts whose vowel marks
/// stack on their letters (Thai, Lao): the font has some of them, but each character is drawn
/// in a cell of its own, so the mark would stand beside its letter.
fn needs_shaping(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x0483..=0x0489 | 0x0E00..=0x0EFF | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Whether a character means the same drawn on its own, left to right.
pub(crate) fn simple(c: char) -> bool {
    !right_to_left(c) && !needs_shaping(c)
}

/// Whether burnt text can show `c` as it is meant: white space, or a glyph of the bundled
/// font that is drawn on its own, left to right.
fn can_draw(c: char) -> bool {
    c.is_whitespace() || crate::gen::has_glyph(c) && simple(c)
}

impl std::fmt::Display for MissingGlyph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let excerpt: String = self.text.chars().take(40).collect::<String>().replace('\n', " / ");
        let more = if self.text.chars().count() > 40 { "…" } else { "" };
        let place = match self.cue {
            Some((n, t)) => format!("subtitle cue {n} (from {t:.3} s, \"{excerpt}{more}\")"),
            None => format!("the watermark \"{excerpt}{more}\""),
        };
        let why = if right_to_left(self.ch) {
            "which is right-to-left text: retina draws text left to right without shaping, so it would come out reversed and unjoined"
        } else if needs_shaping(self.ch) && crate::gen::has_glyph(self.ch) {
            "which needs its marks placed on its letters (a combining accent, or Thai or Lao): retina draws each character in a cell of its own, so a mark would stand beside its letter; write accented Latin letters precomposed (é, not e + U+0301)"
        } else {
            "which the burn font (DejaVu Sans Mono, bundled) does not have: it would be drawn as an empty box"
        };
        write!(
            f,
            "{place} has the character {} (U+{:04X}), {why}. Nothing was written. Burnt text can use {FONT_SCRIPTS}; other scripts (Chinese, Japanese, Korean, Arabic, Hebrew, Devanagari, Thai, emoji, ...) cannot be burnt by retina",
            self.ch, self.ch as u32
        )
    }
}

impl std::error::Error for MissingGlyph {}

/// An invisible formatting character (zero-width spaces and joiners, direction
/// mark, variation selector, byte order mark, soft hyphen, other control).
pub(crate) fn invisible(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x34F | 0x61C | 0x115F..=0x1160 | 0x17B4..=0x17B5 | 0x180B..=0x180F | 0x200B..=0x200F | 0x202A..=0x202E
        | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFF8 | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
        || c.is_control() && !c.is_whitespace()
}

/// `s` without the invisible characters that the font does not draw: they would show as boxes,
/// and leaving them out changes nothing visible.
fn drawable(s: &str) -> String {
    s.chars().filter(|&c| !(invisible(c) && !crate::gen::has_glyph(c))).collect()
}

/// Largest subtitle file `burn` reads.
pub const MAX_SRT_BYTES: u64 = 16 << 20;
/// Most lines one subtitle shows (after wrapping).
pub const MAX_CUE_LINES: usize = 16;

/// Parse SubRip (also accepts WebVTT-style `.` before the milliseconds). Cues are separated by
/// blank lines (a line of spaces counts as blank); CRLF and CR line ends are read as LF.
pub fn parse_srt(s: &str) -> Result<Vec<Cue>> {
    let ts = |t: &str| -> Option<f64> {
        let t = t.trim().replace(',', ".");
        let mut parts: Vec<&str> = t.split(':').collect();
        if parts.len() == 2 {
            parts.insert(0, "0");
        }
        if parts.len() != 3 {
            return None;
        }
        // Digits only: `parse::<f64>` would also take "inf", "NaN" and "-1".
        let num = |x: &str| -> Option<f64> { (!x.is_empty() && x.chars().all(|c| c.is_ascii_digit() || c == '.')).then(|| x.parse::<f64>().ok()).flatten() };
        let t = num(parts[0])? * 3600.0 + num(parts[1])? * 60.0 + num(parts[2].split_whitespace().next()?)?;
        t.is_finite().then_some(t)
    };
    let mut cues = vec![];
    let s = s.replace("\r\n", "\n").replace('\r', "\n").replace('\u{feff}', "");
    let mut blocks: Vec<Vec<&str>> = vec![vec![]];
    for l in s.lines() {
        if l.trim().is_empty() {
            if !blocks.last().unwrap().is_empty() {
                blocks.push(vec![]);
            }
        } else {
            blocks.last_mut().unwrap().push(l);
        }
    }
    let mut seen = 0usize;
    for lines in blocks {
        let Some(i) = lines.iter().position(|l| l.contains("-->")) else { continue };
        seen += 1;
        let number = i.checked_sub(1).and_then(|n| lines[n].trim().parse().ok()).unwrap_or(seen);
        let (a, b) = lines[i].split_once("-->").unwrap();
        let (Some(start), Some(end)) = (ts(a), ts(b)) else { bail!("bad SRT time line: {}", lines[i]) };
        // Drop simple tags such as <i> and {\an8}: a `<` or `{` without its closing mark on
        // the same line is text ("I <3 you").
        let text = lines[i + 1..].iter().map(|l| strip_tags(l)).collect::<Vec<_>>().join("\n");
        if end > start && !text.trim().is_empty() {
            cues.push(Cue { number, start, end, text: text.trim().to_string(), raw: lines[i + 1..].join("\n") });
        }
    }
    if cues.is_empty() {
        bail!("no subtitle found in the SRT file");
    }
    Ok(cues)
}

/// Drop `<...>` and `{...}` from a line; an opening mark without its closing mark later on the
/// line is kept as text. Linear: where the next `>` and `}` are is known from one pass from
/// the end, so a line of unmatched `<` is not rescanned once per mark.
fn strip_tags(line: &str) -> String {
    let cs: Vec<char> = line.chars().collect();
    const NONE: usize = usize::MAX;
    let mut next = vec![(NONE, NONE); cs.len() + 1];
    for i in (0..cs.len()).rev() {
        next[i] = next[i + 1];
        match cs[i] {
            '>' => next[i].0 = i,
            '}' => next[i].1 = i,
            _ => {}
        }
    }
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let close = match cs[i] {
            '<' => next[i + 1].0,
            '{' => next[i + 1].1,
            _ => NONE,
        };
        if close != NONE {
            i = close + 1;
            continue;
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

/// Read a subtitle file: UTF-8, or else Windows-1252 (old SRT files often are; its five
/// unassigned bytes read as the C1 controls, as browsers read them).
fn read_srt(p: &Path) -> Result<Vec<Cue>> {
    let len = std::fs::metadata(p).with_context(|| format!("read {}", p.display()))?.len();
    if len > MAX_SRT_BYTES {
        bail!("{} is {len} bytes; subtitle files over {} MiB are not read", p.display(), MAX_SRT_BYTES >> 20);
    }
    let bytes = std::fs::read(p).with_context(|| format!("read {}", p.display()))?;
    let text = String::from_utf8(bytes).unwrap_or_else(|e| e.into_bytes().iter().map(|&b| windows_1252(b)).collect());
    parse_srt(&text).with_context(|| format!("{}", p.display()))
}

/// A Windows-1252 byte as a character.
fn windows_1252(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C,
        0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
    ];
    match b {
        0x80..=0x9F => char::from_u32(HIGH[(b - 0x80) as usize] as u32).unwrap_or('\u{FFFD}'),
        _ => b as char,
    }
}

/// Text lines rendered white on a translucent dark box, as straight-alpha RGBA, at most
/// `max_w` x `max_h` pixels (the rest is cut).
fn text_patch(lines: &[String], cap: f32, box_alpha: f32, max_w: usize, max_h: usize) -> (usize, usize, Vec<u8>) {
    let pad = (cap * 0.6).round() as i32;
    let line_h = (cap * 1.9).round() as i32;
    let tw = lines.iter().map(|l| crate::gen::text_width(cap, l)).max().unwrap_or(0);
    let pw = ((tw + 2 * pad).max(1) as usize).min(max_w.max(1));
    let ph = ((line_h * lines.len() as i32 + 2 * pad - (line_h - (cap * 1.4) as i32)).max(1) as usize).min(max_h.max(1));
    let mut mask = crate::util::Rgb::new(pw, ph);
    for (i, l) in lines.iter().enumerate() {
        let lw = crate::gen::text_width(cap, l);
        crate::gen::text(&mut mask, pad + (tw - lw) / 2, pad + i as i32 * line_h + (cap * 0.2) as i32, cap, [255, 255, 255], l);
    }
    let mut rgba = vec![0u8; pw * ph * 4];
    for i in 0..pw * ph {
        let c = mask.data[i * 3] as f32 / 255.0;
        // Text over box: colour is white where the glyph covers, black elsewhere.
        let a = c + box_alpha * (1.0 - c);
        let v = if a > 0.0 { (255.0 * c / a).round() as u8 } else { 0 };
        rgba[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, (a * 255.0).round() as u8]);
    }
    (pw, ph, rgba)
}

/// Lines of at most `max_chars` characters, appended to `out` until it holds `max_lines`; a
/// word longer than a line is split. Wrapping stops at the limit: a huge subtitle costs no more
/// than the lines that are shown.
fn wrap_into(text: &str, max_chars: usize, max_lines: usize, out: &mut Vec<String>) {
    let max_chars = max_chars.max(1);
    for para in text.lines() {
        let mut line = String::new();
        let mut line_chars = 0usize;
        for word in para.split_whitespace() {
            let mut chars = word.chars().peekable();
            while chars.peek().is_some() {
                if out.len() >= max_lines {
                    return;
                }
                let piece: String = chars.by_ref().take(max_chars).collect();
                let n = piece.chars().count();
                if line_chars > 0 && line_chars + 1 + n > max_chars {
                    out.push(std::mem::take(&mut line));
                    line_chars = 0;
                    if out.len() >= max_lines {
                        return;
                    }
                }
                if line_chars > 0 {
                    line.push(' ');
                    line_chars += 1;
                }
                line.push_str(&piece);
                line_chars += n;
            }
        }
        if out.len() >= max_lines {
            return;
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
}

/// [`wrap_into`] with no limit but `max_lines`.
fn wrap(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let mut out = vec![];
    wrap_into(text, max_chars, max_lines, &mut out);
    out
}

/// The cues showing at any time, precomputed once: from each boundary time on (until the next
/// one), the first [`MAX_CUE_LINES`] cues showing, in order of start (more could not be shown:
/// every cue takes a line at least). `cues` must be sorted by start. One sweep over the start
/// and end times, so a file of many long overlapping cues costs `O(n log n)` once, not a scan
/// of every earlier cue per frame.
fn cue_spans(cues: &[Cue]) -> Vec<(f64, Vec<u32>)> {
    // (time, 0 = end / 1 = start, cue): at the same time, cues that end go first (a cue shows
    // for start <= t < end).
    let mut ev: Vec<(f64, u8, usize)> = Vec::with_capacity(cues.len() * 2);
    for (i, c) in cues.iter().enumerate() {
        ev.push((c.start, 1, i));
        ev.push((c.end, 0, i));
    }
    ev.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut on = std::collections::BTreeSet::new();
    let mut spans: Vec<(f64, Vec<u32>)> = vec![];
    let mut k = 0;
    while k < ev.len() {
        let t = ev[k].0;
        while k < ev.len() && ev[k].0 == t {
            if ev[k].1 == 1 {
                on.insert(ev[k].2);
            } else {
                on.remove(&ev[k].2);
            }
            k += 1;
        }
        let now: Vec<u32> = on.iter().take(MAX_CUE_LINES).map(|&i| i as u32).collect();
        if spans.last().is_none_or(|s| s.1 != now) {
            spans.push((t, now));
        }
    }
    spans
}

fn place(pos: &str, w: usize, h: usize, pw: usize, ph: usize) -> (i64, i64) {
    let m = (h as f64 * 0.04).round() as i64;
    let (w, h, pw, ph) = (w as i64, h as i64, pw as i64, ph as i64);
    match pos {
        "tl" => (m, m),
        "tr" => (w - pw - m, m),
        "bl" => (m, h - ph - m),
        "center" => ((w - pw) / 2, (h - ph) / 2),
        _ => (w - pw - m, h - ph - m),
    }
}

/// Burn subtitles and/or a watermark into the picture; the audio is copied.
pub fn burn(o: &BurnOpts) -> Result<Value> {
    let inputs: Vec<&Path> = std::iter::once(&o.input).chain(&o.srt).map(|p| p.as_path()).collect();
    whole(&o.out, &inputs, |out| burn_to(&BurnOpts { out, ..o.clone() }))
}

fn burn_to(o: &BurnOpts) -> Result<Value> {
    if o.srt.is_none() && o.watermark.is_none() {
        bail!("nothing to burn: pass --srt <file> and/or --watermark <text or image.png>");
    }
    if !["tl", "tr", "bl", "br", "center"].contains(&o.position.as_str()) {
        bail!("--position must be tl, tr, bl, br or center");
    }
    // Written so that NaN fails too.
    if !(o.opacity >= 0.0 && o.opacity <= 1.0) {
        bail!("--opacity must be between 0 and 1");
    }
    let opacity = o.opacity;
    let mut cues = match &o.srt {
        Some(p) => read_srt(p)?,
        None => vec![],
    };
    // Every character must be one the bundled font draws: a missing one would be burnt in as
    // an empty box, the text lost for good. Checked before anything is decoded or written.
    for c in cues.iter_mut() {
        c.text = drawable(&c.text);
    }
    cues.retain(|c| !c.text.trim().is_empty());
    for c in &cues {
        if let Some(ch) = c.text.chars().find(|&ch| !can_draw(ch)) {
            return Err(MissingGlyph { ch, cue: Some((c.number, c.start)), text: c.text.clone() }.into());
        }
    }
    if o.srt.is_some() && cues.is_empty() {
        bail!("no subtitle with visible text found in the SRT file");
    }
    // In order of start; the cues showing at a time are then found by a binary search.
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    let spans = cue_spans(&cues);
    // A watermark that names an existing image file is drawn as that image.
    let wm_img: Option<(usize, usize, Vec<u8>)> = match &o.watermark {
        Some(w) if Path::new(w).is_file() => Some(read_png_rgba(Path::new(w))?),
        _ => None,
    };
    let wm_text = o.watermark.as_deref().filter(|_| wm_img.is_none()).map(drawable);
    if let Some(t) = &wm_text {
        if let Some(ch) = t.chars().find(|&ch| !can_draw(ch)) {
            return Err(MissingGlyph { ch, cue: None, text: t.clone() }.into());
        }
    }
    let pos = o.position.clone();
    let n_cues = cues.len();
    // Rendered patches, by (cues showing, frame size). Frames come roughly in order, so a few
    // entries are enough; the cache is emptied when it grows.
    type Patch = (usize, usize, Vec<u8>);
    let cache: std::sync::Mutex<std::collections::HashMap<(Vec<usize>, usize, usize), Patch>> = Default::default();
    let cached = |key: (Vec<usize>, usize, usize), make: &dyn Fn() -> Patch| -> Patch {
        if let Some(p) = cache.lock().unwrap().get(&key) {
            return p.clone();
        }
        let p = make();
        let mut c = cache.lock().unwrap();
        if c.len() >= 32 {
            c.clear();
        }
        c.insert(key, p.clone());
        p
    };
    let overlay = move |t: f64, w: usize, h: usize| -> Vec<(i64, i64, usize, usize, Vec<u8>)> {
        let mut v = vec![];
        if let Some(text) = &wm_text {
            let (pw, ph, rgba) = cached((vec![usize::MAX - 1], w, h), &|| {
                let cap = (h as f32 * 0.03).max(8.0);
                let max_chars = ((w as f32 * 0.9) / crate::gen::text_width(cap, "M").max(1) as f32) as usize;
                let lines = wrap(text, max_chars.max(8), 4);
                let (pw, ph, mut rgba) = text_patch(&lines, cap, 0.35, w, h);
                rgba.chunks_exact_mut(4).for_each(|p| p[3] = (p[3] as f32 * opacity).round() as u8);
                (pw, ph, rgba)
            });
            let (x, y) = place(&pos, w, h, pw, ph);
            v.push((x, y, pw, ph, rgba));
        }
        if let Some((iw, ih, img)) = &wm_img {
            // At most a fifth of the frame width.
            let (pw, ph, rgba) = cached((vec![usize::MAX], w, h), &|| {
                let max_w = (w / 5).max(16);
                let (pw, ph) = if *iw > max_w { (max_w, (*ih * max_w / *iw).max(1)) } else { (*iw, *ih) };
                let mut rgba = scale_rgba(img, *iw, *ih, pw, ph);
                rgba.chunks_exact_mut(4).for_each(|p| p[3] = (p[3] as f32 * opacity).round() as u8);
                (pw, ph, rgba)
            });
            let (x, y) = place(&pos, w, h, pw, ph);
            v.push((x, y, pw, ph, rgba));
        }
        // The cues showing at `t`, in order of start (overlapping cues are stacked).
        let on: Vec<usize> = match spans.partition_point(|s| s.0 <= t) {
            0 => vec![],
            i => spans[i - 1].1.iter().map(|&c| c as usize).collect(),
        };
        if !on.is_empty() {
            let (pw, ph, rgba) = cached((on.clone(), w, h), &|| {
                let cap = (h as f32 * 0.035).max(9.0);
                let max_chars = ((w as f32 * 0.9) / crate::gen::text_width(cap, "M").max(1) as f32) as usize;
                let max_lines = (((h as f32 * 0.6) / (cap * 1.9)) as usize).clamp(1, MAX_CUE_LINES);
                let mut lines: Vec<String> = vec![];
                for &i in &on {
                    wrap_into(&cues[i].text, max_chars.max(8), max_lines, &mut lines);
                }
                text_patch(&lines, cap, 0.55, w, h)
            });
            let x = (w as i64 - pw as i64) / 2;
            let y = h as i64 - ph as i64 - (h as f64 * 0.06).round() as i64;
            v.push((x, y, pw, ph, rgba));
        }
        v
    };
    let co =
        ConvertOpts { input: o.input.clone(), out: o.out.clone(), width: None, height: None, fps: None, speed: 1.0, qp: o.qp, no_audio: false, audio: o.audio };
    if !matches!(o.out.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(), Some("mp4" | "m4v" | "mov")) {
        bail!("burn writes MP4: the output must end in .mp4");
    }
    reencode(&co, Some(&overlay), json!({"subtitles": n_cues, "watermark": o.watermark}))
}

/// Largest watermark image: 8192 pixels a side and 64 MiB decoded.
const MAX_WATERMARK_SIDE: u32 = 8192;
const MAX_WATERMARK_BYTES: usize = 64 << 20;

fn read_png_rgba(p: &Path) -> Result<(usize, usize, Vec<u8>)> {
    let mut dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).with_context(|| format!("open {}", p.display()))?));
    dec.set_limits(png::Limits { bytes: MAX_WATERMARK_BYTES });
    let mut r = dec.read_info().with_context(|| format!("{} is not a PNG image, or is larger than {} MiB decoded", p.display(), MAX_WATERMARK_BYTES >> 20))?;
    let (iw, ih) = (r.info().width, r.info().height);
    // The size comes from the file's header: checked before anything is allocated.
    if iw > MAX_WATERMARK_SIDE || ih > MAX_WATERMARK_SIDE || r.output_buffer_size() > MAX_WATERMARK_BYTES {
        bail!("{}: a {iw}x{ih} watermark is too large (at most {MAX_WATERMARK_SIDE} pixels a side and {} MiB)", p.display(), MAX_WATERMARK_BYTES >> 20);
    }
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf)?;
    let (w, h) = (info.width as usize, info.height as usize);
    if info.bit_depth != png::BitDepth::Eight {
        bail!("{}: only 8-bit PNG watermarks are supported", p.display());
    }
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf[..w * h * 4].to_vec(),
        png::ColorType::Rgb => buf[..w * h * 3].chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf[..w * h * 2].chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => buf[..w * h].iter().flat_map(|&c| [c, c, c, 255]).collect(),
        png::ColorType::Indexed => bail!("{}: indexed PNG watermarks are not supported; save it as RGBA", p.display()),
    };
    Ok((w, h, rgba))
}

fn scale_rgba(img: &[u8], w: usize, h: usize, nw: usize, nh: usize) -> Vec<u8> {
    if w == nw && h == nh {
        return img.to_vec();
    }
    let planes: Vec<Vec<u8>> = (0..4).map(|c| img.iter().skip(c).step_by(4).copied().collect()).collect();
    let scaled: Vec<Vec<u8>> = planes.iter().map(|p| frame::scale_plane(p, w, h, w, nw, nh)).collect();
    (0..nw * nh).flat_map(|i| [scaled[0][i], scaled[1][i], scaled[2][i], scaled[3][i]]).collect()
}

#[cfg(test)]
mod tests {
    use super::WebpAnim;

    #[test]
    fn webp_animation_rejects_a_short_frame_and_frees_its_encoder_on_every_path() {
        // A frame shorter than w * h * 3 is an error, not an out-of-bounds read.
        let mut a = WebpAnim::new(8, 6, 75.0).unwrap();
        assert!(a.add(&[0u8; 8 * 6 * 3 - 1], false, 0).is_err());
        a.add(&[128u8; 8 * 6 * 3], false, 0).unwrap();
        drop(a); // abandoned after an error: Drop deletes the encoder.
        let dir = std::env::temp_dir().join(format!("retina-webp-anim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("a.webp");
        let mut a = WebpAnim::new(8, 6, 75.0).unwrap();
        a.add(&[200u8; 8 * 6 * 3], false, 0).unwrap();
        a.add(&[20u8; 8 * 6 * 3], false, 100).unwrap();
        a.finish(200, &out).unwrap();
        let b = std::fs::read(&out).unwrap();
        assert!(b.starts_with(b"RIFF") && &b[8..12] == b"WEBP", "not a WebP file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod pcm_limit_tests {
    use super::*;

    #[test]
    fn sample_limit_does_not_depend_on_memory() {
        assert!(check_pcm_samples(audio::MAX_PCM_SAMPLES, 2).is_ok());
        let e = check_pcm_samples(audio::MAX_PCM_SAMPLES + 1, 2).unwrap_err().to_string();
        assert!(e.starts_with("joined audio is too long"), "{e}");
        assert!(check_pcm_samples(usize::MAX, 1).unwrap_err().to_string().starts_with("the audio is too long"));
    }
}
