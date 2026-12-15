//! The `ffmpeg`-compatible command: inputs -> filtergraphs -> outputs.

use super::args::{self, Job, Unsupported};
use super::filter::*;
use super::graph::{self, Opts};
use super::input::{self, InFile, Msg};
use super::output::{self, Fmt, OutFile};
use super::registry;
use super::select::{self, Feed};
use super::stage;
use crate::media::streams::Stream;
use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;
use std::sync::mpsc::{sync_channel, Receiver};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dest {
    Node(usize, usize),
    Out(usize),
}

struct Node {
    label: String,
    class: String,
    opts: Opts,
    addr: u64,
    filter: Box<dyn Filter>,
    in_media: Vec<Media>,
    out_media: Vec<Media>,
    inputs: Vec<Option<PadInfo>>,
    outputs: Vec<PadInfo>,
    out_links: Vec<Option<Dest>>,
    ended: Vec<bool>,
    /// When each input that ended ends.
    ends: Vec<Option<End>>,
    /// The output's `-r`: it repeats no frame past the last one, unlike the fps filter.
    ends_with_last: bool,
    finished: bool,
    configured: bool,
    hoisted: bool,
    /// A filter still producing after its inputs ended (apad): the time its next frame starts.
    gen_t: Option<f64>,
}

struct Source {
    file: usize,
    stream: usize,
    dests: Vec<Dest>,
    head: Vec<usize>,
    /// Nothing reads the decoded pictures (only picture-blind filters up to a null output):
    /// the decoder threads drop the pixels instead of copying them out ([`DropPixels`]).
    blind: bool,
}

/// FFmpeg's output frame sync (fftools video_sync_process) for MP4: VFR by default (frames
/// land on the encoder's 1/rate ticks; one that would share a tick is dropped), CFR with `-r` or
/// `-fps_mode cfr` (frames are dropped or repeated to keep every tick).
struct Vsync {
    /// Encoder time base (1/rate).
    tb: Q,
    cfr: bool,
    /// Output start (-ss) in `tb` ticks. The written timestamps start at 0 (FFmpeg subtracts
    /// the output start time, with or without -copyts); the stream's end for -shortest stays
    /// on the input's timeline.
    offset: i64,
    /// The same start in unrounded ticks: FFmpeg subtracts it at its fine resolution
    /// (adjust_frame_pts_to_encoder_tb), so a start between ticks moves the frames' sync.
    offset_f: f64,
    next: i64,
    vscfr: bool,
    written: u64,
    last: Option<VFrame>,
    /// The last three counts of previous-frame repeats (FFmpeg's frames_prev_hist).
    hist: [u64; 3],
}

impl Vsync {
    /// How many times to write the previous frame, then the total to write (pts in `in_tb`).
    /// The writes take timestamps `next`, `next + 1`, ...
    fn plan(&mut self, pts: i64, dur: i64, in_tb: Q) -> (u64, u64) {
        let extra_bits = (29 - (63 - (self.tb.den.max(1) as u64).leading_zeros() as i64)).clamp(0, 16);
        let fine = Q::new(self.tb.num, self.tb.den << extra_bits);
        let mut sync = (rescale(pts, in_tb, fine) as f64 - (self.offset_f * (1u64 << extra_bits) as f64).round()) / (1u64 << extra_bits) as f64;
        if sync != sync.round_ties_even() {
            sync += sync.signum() / (1u64 << 17) as f64;
        }
        // The frame's duration in encoder ticks (not rounded).
        let duration = dur.max(0) as f64 * in_tb.f() / self.tb.f();
        let mut delta0 = sync - self.next as f64;
        let mut delta = delta0 + duration;
        if delta0 < 0.0 && delta > 0.0 {
            sync = self.next as f64;
            delta0 = 0.0;
        }
        let (mut nb, mut prev) = (1u64, 0u64);
        if self.cfr {
            if self.vscfr && self.written == 0 && delta0 >= 0.5 {
                delta = duration;
                delta0 = 0.0;
                self.next = sync.round_ties_even() as i64;
            }
            if delta < -1.1 {
                nb = 0;
            } else if delta > 1.1 {
                nb = (delta as f32).round_ties_even() as u64;
                if delta0 > 1.1 {
                    prev = (delta0 - 0.6).round_ties_even() as u64;
                }
            }
        } else if delta <= -0.6 {
            nb = 0;
        } else if delta > 0.6 {
            self.next = sync.round_ties_even() as i64;
        }
        let prev = prev.min(nb);
        self.hist = [prev, self.hist[0], self.hist[1]];
        (prev, nb)
    }
}

struct OStream {
    vsync: Option<Vsync>,
    /// Fed straight by this input file (not by -filter_complex).
    src_file: Option<usize>,
    file: usize,
    media: Media,
    info: Option<PadInfo>,
    done: bool,
    frames: u64,
    last_t: f64,
    /// -shortest: frames starting at or after this time are not written.
    limit: f64,
    /// Description of what feeds it, for "Stream mapping".
    from: String,
    /// Time of the first audio sample written (for -t on encoders with a fixed frame size).
    first_t: Option<f64>,
}

struct Graph {
    nodes: Vec<Node>,
    sources: Vec<Source>,
    outs: Vec<OStream>,
    level: i32,
    json: Option<Vec<serde_json::Value>>,
}

fn addr_of(i: usize) -> u64 {
    0x5a3c_7e40_0000 + (i as u64) * 0x1c40
}

impl Graph {
    fn add(&mut self, name: &str, id: Option<&str>, args: Option<&str>, index: usize, linked: usize) -> Result<usize> {
        let def = registry::find(name)
            .ok_or_else(|| anyhow::Error::new(Unsupported(format!("No such filter: '{name}'. Retina implements: {}", registry::names().join(", ")))))?;
        let opts = Opts::parse(args, def.shorthand).map_err(|e| anyhow!("{name}: {e}"))?;
        for k in opts.keys() {
            if !def.options.contains(&k) {
                return Err(anyhow::Error::new(Unsupported(format!("filter {name}: option '{k}' is not supported (supported: {})", def.options.join(", ")))));
            }
        }
        for (k, v) in opts.pairs() {
            registry::in_range(name, k, v)?;
        }
        let filter = (def.make)(&opts, &Env { index, linked_inputs: linked, _p: std::marker::PhantomData }).map_err(|e| {
            if e.downcast_ref::<Unsupported>().is_some() {
                e
            } else {
                anyhow!("{name}: {e}")
            }
        })?;
        let (inm, outm) = (filter.inputs(), filter.outputs());
        let label = match id {
            Some(id) => format!("{name}@{id}"),
            None => format!("Parsed_{name}_{index}"),
        };
        let i = self.nodes.len();
        self.nodes.push(Node {
            label,
            class: name.to_string(),
            opts,
            addr: addr_of(i),
            filter,
            inputs: vec![None; inm.len()],
            outputs: vec![],
            out_links: vec![None; outm.len()],
            ended: vec![false; inm.len()],
            ends: vec![None; inm.len()],
            ends_with_last: false,
            in_media: inm,
            out_media: outm,
            finished: false,
            gen_t: None,
            configured: false,
            hoisted: false,
        });
        Ok(i)
    }

    /// An implicit filter (fps for -r, aresample for -ar), named as FFmpeg names its own.
    fn add_auto(&mut self, name: &str, args: &str) -> Result<usize> {
        let i = self.add(name, None, Some(args), 0, 1)?;
        self.nodes[i].label = format!("auto_{name}_{i}");
        Ok(i)
    }

    fn source_for(&mut self, file: usize, stream: usize) -> usize {
        if let Some(i) = self.sources.iter().position(|s| s.file == file && s.stream == stream) {
            return i;
        }
        self.sources.push(Source { file, stream, dests: vec![], head: vec![], blind: false });
        self.sources.len() - 1
    }
}

/// A simple filtergraph (-vf/-af) with internal labels, such as
/// `split[a][b];[a]palettegen[p];[b][p]paletteuse`: like FFmpeg, it is valid when exactly one
/// input pad and one output pad stay unconnected. Returns where the output attaches.
fn labelled_simple(g: &mut Graph, pg: &graph::Graph, text: &str, input: Attach) -> Result<Attach> {
    let mut idx = 0usize;
    let (mut pins, mut pouts, mut open_in, mut open_out) = (vec![], vec![], vec![], vec![]);
    for chain in &pg.chains {
        let mut prev: Option<usize> = None;
        for (k, fs) in chain.iter().enumerate() {
            let n = g.add(&fs.name, fs.id.as_deref(), fs.args.as_deref(), idx, fs.inputs.len())?;
            idx += 1;
            let nin = g.nodes[n].in_media.len();
            let mut pad = 0usize;
            for l in &fs.inputs {
                if pad >= nin {
                    bail!("filter {} has {nin} inputs, more labels were given", fs.name);
                }
                pins.push((l.clone(), n, pad));
                pad += 1;
            }
            if let Some(p) = prev {
                if pad < nin {
                    if let Some(o) = (0..g.nodes[p].out_links.len())
                        .find(|&o| g.nodes[p].out_links[o].is_none() && !pouts.iter().any(|x: &(String, usize, usize)| x.1 == p && x.2 == o))
                    {
                        g.nodes[p].out_links[o] = Some(Dest::Node(n, pad));
                        pad += 1;
                    }
                }
            }
            if k == 0 {
                while pad < nin {
                    open_in.push((n, pad));
                    pad += 1;
                }
            }
            for (o, l) in fs.outputs.iter().enumerate() {
                pouts.push((l.clone(), n, o));
            }
            prev = Some(n);
        }
        if let Some(p) = prev {
            for o in 0..g.nodes[p].out_links.len() {
                if g.nodes[p].out_links[o].is_none() && !pouts.iter().any(|x| x.1 == p && x.2 == o) {
                    open_out.push((p, o));
                }
            }
        }
    }
    for (l, n, pad) in pins {
        match pouts.iter().position(|x| x.0 == l) {
            Some(pos) => {
                let (_, s, o) = pouts.remove(pos);
                g.nodes[s].out_links[o] = Some(Dest::Node(n, pad));
            }
            None => open_in.push((n, pad)),
        }
    }
    open_out.extend(pouts.into_iter().map(|(_, n, o)| (n, o)));
    if open_in.len() != 1 || open_out.len() != 1 {
        bail!("Simple filtergraph '{text}' was expected to have exactly 1 input and 1 output. However, it had more. Perhaps you used -vf/-af where -filter_complex is needed");
    }
    attach(g, input, Dest::Node(open_in[0].0, open_in[0].1));
    Ok(Attach::Pad(open_out[0].0, open_out[0].1))
}

/// The complex filtergraphs of a job, and their outputs that wait for an output file: with a
/// name (for -map) and without one (for the first output).
struct Complex {
    g: Graph,
    labelled: Vec<(String, usize, usize)>,
    unlabelled: Vec<(usize, usize)>,
}

impl Complex {
    /// The streams of output number `oi`, in order.
    fn streams(&mut self, files: &[InFile], oi: usize, o: &args::Output) -> Result<Vec<(Media, Feed)>> {
        let loose = if oi == 0 { std::mem::take(&mut self.unlabelled) } else { vec![] };
        let (g, labelled) = (&self.g, &mut self.labelled);
        let label = |l: &str| -> Result<(Media, Feed)> {
            let pos = labelled.iter().position(|x| x.0 == l).ok_or_else(|| anyhow!("Output with label '{l}' does not exist in any defined filter graph"))?;
            let (_, n, o) = labelled.remove(pos);
            Ok((g.nodes[n].out_media[o], Feed::Pad(n, o)))
        };
        let loose = loose.into_iter().map(|(n, o)| (g.nodes[n].out_media[o], Feed::Pad(n, o))).collect();
        select::streams(files, o, output::format_of(o)?, label, loose)
    }
}

/// An output's streams as its options see them: the kind, and the language and title that come
/// with a stream taken straight from an input.
fn described(files: &[InFile], feeds: &[(Media, Feed)]) -> Vec<Stream> {
    let kind = |m: Media| if m == Media::Video { 'v' } else { 'a' };
    feeds
        .iter()
        .map(|(m, f)| match f {
            Feed::Stream(f, s) => files[*f].rows[files[*f].streams[*s].index].clone(),
            Feed::Pad(..) => Stream { kind: kind(*m), ..Default::default() },
        })
        .collect()
}

fn complex(job: &Job, files: &[InFile]) -> Result<Complex> {
    let mut g = Graph { nodes: vec![], sources: vec![], outs: vec![], level: job.global.level, json: job.global.json.as_ref().map(|_| vec![]) };
    // Streams that a complex graph consumed (for its inputs without a label).
    let mut used: Vec<Vec<bool>> = files.iter().map(|f| vec![false; f.streams.len()]).collect();
    // Complex graphs: labelled outputs wait for -map; unlabelled ones go to the first output.
    let mut labelled: Vec<(String, usize, usize)> = vec![];
    let mut unlabelled: Vec<(usize, usize)> = vec![];
    for text in &job.global.filter_complex {
        let pg = graph::parse(text)?;
        let mut idx = 0usize;
        let mut pending_in: Vec<(String, usize, usize)> = vec![];
        let mut pending_out: Vec<(String, usize, usize)> = vec![];
        let mut loose: Vec<(usize, usize)> = vec![];
        for chain in &pg.chains {
            let mut prev: Option<usize> = None;
            for (k, fs) in chain.iter().enumerate() {
                let n = g.add(&fs.name, fs.id.as_deref(), fs.args.as_deref(), idx, fs.inputs.len())?;
                idx += 1;
                let nin = g.nodes[n].in_media.len();
                let mut pad = 0usize;
                for l in &fs.inputs {
                    if pad >= nin {
                        bail!("filter {} has {nin} inputs, more labels were given", fs.name);
                    }
                    pending_in.push((l.clone(), n, pad));
                    pad += 1;
                }
                if let Some(p) = prev {
                    if pad < nin {
                        // The previous filter's first unlinked output feeds this one.
                        if let Some(o) =
                            (0..g.nodes[p].out_links.len()).find(|&o| g.nodes[p].out_links[o].is_none() && !pending_out.iter().any(|x| x.1 == p && x.2 == o))
                        {
                            g.nodes[p].out_links[o] = Some(Dest::Node(n, pad));
                            pad += 1;
                        }
                    }
                }
                // Unlabelled inputs of the first filter wait for the labelled ones.
                if k == 0 {
                    loose.extend((pad..nin).map(|pad| (n, pad)));
                }
                for (o, l) in fs.outputs.iter().enumerate() {
                    pending_out.push((l.clone(), n, o));
                }
                prev = Some(n);
            }
            // Unlabelled outputs of the last filter.
            if let Some(p) = prev {
                for o in 0..g.nodes[p].out_links.len() {
                    if g.nodes[p].out_links[o].is_none() && !pending_out.iter().any(|x| x.1 == p && x.2 == o) {
                        unlabelled.push((p, o));
                    }
                }
            }
        }
        // Resolve labels: an output label feeding an input label of the same graph.
        for (l, n, pad) in pending_in {
            if let Some(pos) = pending_out.iter().position(|x| x.0 == l) {
                let (_, src, o) = pending_out.remove(pos);
                g.nodes[src].out_links[o] = Some(Dest::Node(n, pad));
            } else {
                let m = g.nodes[n].in_media[pad];
                let (fi, si) = select::label(files, &l, m)?;
                used[fi][si] = true;
                let s = g.source_for(fi, si);
                g.sources[s].dests.push(Dest::Node(n, pad));
            }
        }
        // Each of those takes the first stream of its kind that nothing reads yet.
        for (n, pad) in loose {
            let m = g.nodes[n].in_media[pad];
            let free =
                files.iter().enumerate().find_map(|(fi, f)| (0..f.streams.len()).find(|&si| f.streams[si].media == m && !used[fi][si]).map(|si| (fi, si)));
            let (fi, si) = free.ok_or_else(|| anyhow!("Cannot find a matching stream for unlabeled input pad {pad} on filter {}", g.nodes[n].label))?;
            used[fi][si] = true;
            let s = g.source_for(fi, si);
            g.sources[s].dests.push(Dest::Node(n, pad));
        }
        labelled.extend(pending_out);
    }
    if let Some((l, n, _)) = labelled.iter().find(|x| !job.outputs.iter().any(|o| o.maps.iter().any(|m| m.trim_matches(['[', ']']) == x.0))) {
        bail!("Filter {} has an unconnected output (label [{l}]): map it with -map '[{l}]'", g.nodes[*n].label);
    }
    Ok(Complex { g, labelled, unlabelled })
}

/// Connect each output's streams (`feeds`) to the graph and configure it.
fn build(job: &Job, files: &[InFile], mut g: Graph, feeds: Vec<Vec<(Media, Feed)>>, outs: &mut [OutFile]) -> Result<Graph> {
    for (oi, (of, feeds)) in outs.iter_mut().zip(feeds).enumerate() {
        let spec = of.spec.clone();
        let fmt = of.fmt;
        for (media, feed) in feeds {
            // Simple filtergraph from -vf / -af (only on streams straight from an input).
            let chain_text = match (media, &feed) {
                (Media::Video, Feed::Stream(..)) => spec.vf.clone(),
                (Media::Audio, Feed::Stream(..)) => spec.af.clone(),
                _ => None,
            };
            let from = match &feed {
                Feed::Stream(f, s) => format!("Stream #{f}:{} ({})", files[*f].streams[*s].index, files[*f].streams[*s].codec),
                Feed::Pad(n, o) => format!("{}:out{o}", g.nodes[*n].label),
            };
            let feed_src = match &feed {
                Feed::Stream(f, _) => Some(*f),
                Feed::Pad(..) => None,
            };
            // `cur`: where the next filter (or the output) attaches.
            let mut cur: Attach = match feed {
                Feed::Stream(f, s) => Attach::Source(g.source_for(f, s)),
                Feed::Pad(n, o) => Attach::Pad(n, o),
            };
            if let Some(text) = chain_text {
                let mut pg = graph::parse(&text)?;
                // -sws_flags: the flags of the scalers that name none.
                if let Some(flags) = &spec.sws_flags {
                    for f in pg.chains.iter_mut().flat_map(|c| c.iter_mut()).filter(|f| f.name == "scale") {
                        match &mut f.args {
                            Some(a) if a.contains("flags=") => {}
                            Some(a) => a.push_str(&format!(":flags={flags}")),
                            None => f.args = Some(format!("flags={flags}")),
                        }
                    }
                }
                let plain = pg.chains.len() == 1 && pg.chains[0].iter().all(|f| f.inputs.is_empty() && f.outputs.is_empty());
                if !plain {
                    cur = labelled_simple(&mut g, &pg, &text, cur)?;
                }
                for (idx, fs) in pg.chains[0].iter().enumerate().filter(|_| plain) {
                    if !fs.inputs.is_empty() || !fs.outputs.is_empty() {
                        bail!("Simple filtergraph '{text}' must not use labels; use -filter_complex");
                    }
                    let n = g.add(&fs.name, fs.id.as_deref(), fs.args.as_deref(), idx, 1)?;
                    if g.nodes[n].in_media.len() != 1 {
                        bail!("filter {} needs {} inputs: use -filter_complex", fs.name, g.nodes[n].in_media.len());
                    }
                    if g.nodes[n].out_media.len() != 1 {
                        bail!(
                            "Simple filtergraph '{text}' was expected to have exactly 1 output; {} has {}: use -filter_complex",
                            fs.name,
                            g.nodes[n].out_media.len()
                        );
                    }
                    attach(&mut g, cur, Dest::Node(n, 0));
                    cur = Attach::Pad(n, 0);
                }
            }
            // Implicit filters for output options, as FFmpeg inserts them.
            if media == Media::Video {
                if let Some((w, h)) = spec.size {
                    let flags = spec.sws_flags.as_deref().map_or(String::new(), |f| format!(":flags={f}"));
                    let n = g.add_auto("scale", &format!("{w}:{h}{flags}"))?;
                    attach(&mut g, cur, Dest::Node(n, 0));
                    cur = Attach::Pad(n, 0);
                }
                if let Some(r) = spec.r.filter(|_| !cfr_output(fmt, &spec)) {
                    let n = g.add_auto("fps", &format!("{}/{}", r.num, r.den))?;
                    g.nodes[n].ends_with_last = true;
                    attach(&mut g, cur, Dest::Node(n, 0));
                    cur = Attach::Pad(n, 0);
                }
                if spec.t.is_some() || spec.to.is_some() || spec.ss.is_some() {
                    // FFmpeg's output trim: start at -ss, then the recording time (-t, or -to
                    // minus -ss) from the first frame it keeps. The encoder then also stops at
                    // the recording time on the output timeline (see `recording_time`).
                    let mut a = vec![];
                    if let Some(s) = spec.ss {
                        a.push(format!("start={s}"));
                    }
                    if let Some(d) = recording_time(&spec) {
                        a.push(format!("duration={d}"));
                    }
                    let n = g.add_auto("trim", &a.join(":"))?;
                    attach(&mut g, cur, Dest::Node(n, 0));
                    cur = Attach::Pad(n, 0);
                }
            } else {
                if spec.ar.is_some() || spec.ac.is_some() {
                    let mut a = vec![];
                    if let Some(r) = spec.ar {
                        a.push(format!("sample_rate={r}"));
                    }
                    if let Some(c) = spec.ac {
                        a.push(format!("ochl={c}c"));
                    }
                    a.push(format!("osf={}", if super::filters::audio::output_sample_float(&spec) { "flt" } else { "s16" }));
                    let n = g.add_auto("aresample", &a.join(":"))?;
                    attach(&mut g, cur, Dest::Node(n, 0));
                    cur = Attach::Pad(n, 0);
                }
                if spec.t.is_some() || spec.to.is_some() || spec.ss.is_some() {
                    let mut a = vec![];
                    if let Some(s) = spec.ss {
                        a.push(format!("start={s}"));
                    }
                    // FFmpeg's -t on audio is two cuts: atrim's duration from the first sample
                    // here, and (without -ss) whole frames that start at or after -t on the
                    // output timeline, dropped before the encoder (see `deliver`).
                    if let Some(t) = spec.t {
                        a.push(format!("duration={t}"));
                    }
                    if let (Some(t), None) = (spec.to, spec.t) {
                        a.push(format!("end={t}"));
                    }
                    let n = g.add_auto("atrim", &a.join(":"))?;
                    attach(&mut g, cur, Dest::Node(n, 0));
                    cur = Attach::Pad(n, 0);
                }
            }
            let os = g.outs.len();
            let src_file = match (&feed_src, job.global.filter_complex.is_empty()) {
                (Some(f), true) => Some(*f),
                _ => None,
            };
            g.outs.push(OStream {
                vsync: None,
                src_file,
                file: oi,
                media,
                info: None,
                done: (if media == Media::Video { spec.frames_v } else { spec.frames_a }) == Some(0),
                frames: 0,
                last_t: 0.0,
                limit: f64::INFINITY,
                from,
                first_t: None,
            });
            attach(&mut g, cur, Dest::Out(os));
            let _ = &of;
        }
    }
    for node in &g.nodes {
        if let Some(o) = node.out_links.iter().position(|l| l.is_none()) {
            bail!("Filter {} has an unconnected output (number {o})", node.label);
        }
    }
    for node in g.nodes.iter_mut() {
        let linked: Vec<bool> = node.out_links.iter().map(|l| l.is_some()).collect();
        node.filter.connected(&linked);
    }
    configure(&mut g, files)?;
    // MP4 video goes through FFmpeg's frame sync (its default -fps_mode for MP4 is vfr).
    for os in g.outs.iter_mut() {
        let spec = &outs[os.file].spec;
        if os.media != Media::Video || !cfr_output(outs[os.file].fmt, spec) {
            continue;
        }
        let Some(PadInfo::V(v)) = os.info.as_mut() else { continue };
        // FFmpeg's auto mode: CFR for image sequences and raw samples (they hold no times), VFR
        // for the others.
        let cfr = spec.r.is_some()
            || matches!(spec.fps_mode.as_deref(), Some("cfr" | "1"))
            || (matches!(outs[os.file].fmt, Fmt::Image2 | Fmt::Raw) && matches!(spec.fps_mode.as_deref(), None | Some("auto" | "-1")));
        let known = spec.r.or(Some(v.fps).filter(|q| q.num > 0 && q.den > 0));
        // The encoder's time base (fftools choose_out_timebase): 1/rate; with no known rate,
        // the frames' own time base in VFR and 1/25 in CFR.
        let tb = match (known, cfr) {
            (Some(r), _) => r.inv(),
            (None, true) => Q::new(1, 25),
            (None, false) => v.tb,
        };
        // VSCFR (no repeats of the first frame to fill a gap before it): a single-stream input,
        // or an image sequence with -copyts (FFmpeg starts it at the first frame's time).
        let vscfr = spec.fps_mode.is_none() && (os.src_file.is_some_and(|f| files[f].streams.len() == 1) || (job.copyts && outs[os.file].fmt == Fmt::Image2));
        // `deliver` subtracts the output -ss before the sync: the sync's ticks start there, as
        // the written timestamps do (`offset` keeps the start for -shortest).
        let offset = spec.ss.map(|ss| (ss / tb.f()).round() as i64).unwrap_or(0);
        os.vsync = Some(Vsync { tb, cfr, offset, offset_f: 0.0, next: 0, vscfr, written: 0, last: None, hist: [0; 3] });
        if let Some(r) = known.or(cfr.then_some(Q::new(25, 1))) {
            v.fps = r;
        }
    }
    hoist(&mut g);
    luma_only(&mut g, outs);
    blind_sources(&mut g, outs);
    Ok(g)
}

/// A video source whose pictures nobody reads: no hoisted map, then only picture-blind filters
/// (setpts, settb, fps, trim, select without scene, null) up to a null output. Its frames still
/// go through decoding and timing; their pixels are not copied out (FFmpeg passes reference-
/// counted frames there and never touches them).
fn blind_sources(g: &mut Graph, outs: &[OutFile]) {
    for s in 0..g.sources.len() {
        let src = &g.sources[s];
        let ([d], true) = (src.dests.as_slice(), src.head.is_empty()) else { continue };
        let mut d = *d;
        let mut ok = false;
        for _ in 0..64 {
            match d {
                Dest::Out(os) => {
                    ok = g.outs[os].media == Media::Video && outs[g.outs[os].file].fmt == Fmt::Null;
                    break;
                }
                Dest::Node(n, 0) => {
                    let node = &g.nodes[n];
                    if node.in_media.len() != 1 || node.out_links.len() != 1 || !node.filter.picture_blind() {
                        break;
                    }
                    let Some(next) = node.out_links[0] else { break };
                    d = next;
                }
                Dest::Node(..) => break,
            }
        }
        g.sources[s].blind = ok;
    }
}

/// After [`hoist`]: when every filter between a source's hoisted maps and a null output only
/// reads luma or ignores the pictures (scale,scdet / scale,blackdetect to `-f null`), the last
/// map may skip its chroma work. FFmpeg scales the chroma planes and never reads them there.
fn luma_only(g: &mut Graph, outs: &[OutFile]) {
    for s in 0..g.sources.len() {
        let (Some(&last), [d]) = (g.sources[s].head.last(), g.sources[s].dests.as_slice()) else { continue };
        let mut d = *d;
        let mut ok = false;
        for _ in 0..64 {
            match d {
                Dest::Out(os) => {
                    ok = g.outs[os].media == Media::Video && outs[g.outs[os].file].fmt == Fmt::Null;
                    break;
                }
                Dest::Node(n, 0) => {
                    let node = &g.nodes[n];
                    if node.in_media.len() != 1 || node.out_links.len() != 1 || !(node.filter.reads_luma_only() || node.filter.picture_blind()) {
                        break;
                    }
                    let Some(next) = node.out_links[0] else { break };
                    d = next;
                }
                Dest::Node(..) => break,
            }
        }
        if ok {
            g.nodes[last].filter.luma_only();
        }
    }
}

/// The output's recording time (FFmpeg's `recording_time`): -t, else -to minus -ss.
fn recording_time(spec: &args::Output) -> Option<f64> {
    spec.t.or(spec.to.map(|to| to - spec.ss.unwrap_or(0.0)))
}

/// FFmpeg's encoder check (check_recording_time) for a video frame at `t` seconds on the output
/// timeline: the frame's timestamp in the encoder's 1/rate ticks (rounded as its frame sync
/// rounds it) at or past the recording time ends the stream.
fn past_recording_time(t: f64, rate: Q, limit: f64) -> bool {
    let tick = if rate.num > 0 && rate.den > 0 { rate.inv().f() } else { 0.0 };
    let t = if tick > 0.0 { (t / tick).round_ties_even() * tick } else { t };
    t >= limit - 1e-9
}

/// Whether video to this output goes through FFmpeg's frame sync (MP4, Matroska, WebM, GIF, NUT,
/// raw samples and numbered image sequences unless -fps_mode passthrough; the others when the
/// command asks for a constant rate). A single image (a frame grab, a sheet, -update)
/// shows no repeat or drop, and keeps the plan that decodes only the frames it uses.
fn cfr_output(fmt: Fmt, spec: &args::Output) -> bool {
    let synced = matches!(fmt, Fmt::Mp4 | Fmt::Mkv | Fmt::Webm | Fmt::Gif | Fmt::Nut | Fmt::Raw)
        || (fmt == Fmt::Image2 && output::is_pattern(&spec.path) && !spec.update);
    match spec.fps_mode.as_deref() {
        Some("cfr" | "1") => synced || !matches!(fmt, Fmt::Image2 | Fmt::Null),
        Some("vfr" | "2" | "auto" | "-1") => synced,
        Some(_) => false,
        None => synced,
    }
}

#[derive(Clone, Copy)]
enum Attach {
    Source(usize),
    Pad(usize, usize),
}

fn attach(g: &mut Graph, a: Attach, d: Dest) {
    match a {
        Attach::Source(s) => g.sources[s].dests.push(d),
        Attach::Pad(n, o) => g.nodes[n].out_links[o] = Some(d),
    }
}

/// A filter's output pictures must have a size FFmpeg accepts (pad, tile, scale, ... with
/// huge sizes fail here, before any frame is allocated).
fn check_outputs(label: &str, outs: &[PadInfo]) -> Result<()> {
    for o in outs {
        if let PadInfo::V(v) = o {
            check_picture_size(v.w, v.h).map_err(|e| anyhow!("{label}: {e}"))?;
        }
    }
    Ok(())
}

fn configure(g: &mut Graph, files: &[InFile]) -> Result<()> {
    // Source formats into their destinations.
    let mut queue: VecDeque<(Dest, PadInfo)> = VecDeque::new();
    for s in &g.sources {
        let info = files[s.file].streams[s.stream].info.clone();
        if let PadInfo::V(v) = &info {
            check_picture_size(v.w, v.h).map_err(|e| anyhow!("Input #{} stream #{}: {e}", s.file, s.stream))?;
        }
        for d in &s.dests {
            queue.push_back((*d, info.clone()));
        }
    }
    // Filters with no inputs (sources inside -filter_complex) configure first.
    for node in g.nodes.iter_mut().filter(|n| n.in_media.is_empty()) {
        let outs = node.filter.configure(&[]).map_err(|e| if e.downcast_ref::<Unsupported>().is_some() { e } else { anyhow!("{}: {e}", node.label) })?;
        check_outputs(&node.label, &outs)?;
        node.outputs = outs.clone();
        node.configured = true;
        for (o, oi) in outs.into_iter().enumerate() {
            if let Some(dd) = node.out_links.get(o).copied().flatten() {
                queue.push_back((dd, oi));
            }
        }
    }
    while let Some((d, info)) = queue.pop_front() {
        match d {
            Dest::Out(o) => g.outs[o].info = Some(info),
            Dest::Node(n, pad) => {
                let node = &mut g.nodes[n];
                if node.in_media[pad] != info.media() {
                    bail!("filter {}: input {pad} expects {:?}, got {:?}", node.label, node.in_media[pad], info.media());
                }
                node.inputs[pad] = Some(info);
                if node.configured || node.inputs.iter().any(|i| i.is_none()) {
                    continue;
                }
                let ins: Vec<PadInfo> = node.inputs.iter().map(|i| i.clone().unwrap()).collect();
                let outs =
                    node.filter.configure(&ins).map_err(|e| if e.downcast_ref::<Unsupported>().is_some() { e } else { anyhow!("{}: {e}", node.label) })?;
                check_outputs(&node.label, &outs)?;
                node.outputs = outs.clone();
                node.configured = true;
                for (o, oi) in outs.into_iter().enumerate() {
                    if let Some(dd) = node.out_links.get(o).copied().flatten() {
                        queue.push_back((dd, oi));
                    }
                }
            }
        }
    }
    for n in &g.nodes {
        if !n.configured {
            bail!("filter {} has an input that nothing feeds", n.label);
        }
        // An option the filter takes by name and does nothing with.
        if let Some(k) = n.opts.unread().into_iter().find(|k| registry::no_effect(&n.class, k).is_none()) {
            return Err(args::unsupported(format!("filter {}: option '{k}' is not applied by Retina", n.class)));
        }
    }
    Ok(())
}

/// Move the stateless video filters at the start of a source's chain onto the decoder's worker
/// threads (they then run on several frames at once). Filters that only retime or retag frames
/// ([`Filter::commutes_with_maps`]) stay in the graph, and the maps after them move ahead of
/// them: HyperFrames' extraction chain starts with `tpad,settb,setpts,...,fps,setparams` before
/// its scale and format conversions.
fn hoist(g: &mut Graph) {
    for s in 0..g.sources.len() {
        if g.sources[s].dests.len() != 1 {
            continue;
        }
        // The last filter left in the chain so far (None: the source itself).
        let mut kept: Option<usize> = None;
        let mut d = g.sources[s].dests[0];
        for _ in 0..256 {
            let Dest::Node(n, 0) = d else { break };
            let node = &g.nodes[n];
            if node.in_media.len() != 1 || node.out_links.len() != 1 {
                break;
            }
            let Some(next) = node.out_links[0] else { break };
            if node.filter.as_map().is_some() {
                g.nodes[n].hoisted = true;
                g.sources[s].head.push(n);
                match kept {
                    None => g.sources[s].dests[0] = next,
                    Some(k) => g.nodes[k].out_links[0] = Some(next),
                }
            } else if node.filter.commutes_with_maps() {
                kept = Some(n);
            } else {
                break;
            }
            d = next;
        }
    }
}

fn hms(t: f64) -> String {
    if !t.is_finite() {
        return "N/A".into();
    }
    let t = t.max(0.0);
    let cs = (t * 100.0).round() as i64;
    format!("{:02}:{:02}:{:02}.{:02}", cs / 360000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

fn print_inputs(files: &[InFile]) {
    print_inputs_from(0, files)
}

/// The inputs' summary, numbered from `first`.
fn print_inputs_from(first: usize, files: &[InFile]) {
    for (i, f) in files.iter().enumerate().map(|(i, f)| (first + i, f)) {
        eprintln!("Input #{i}, {}, from '{}':", f.format, stage::shown(&f.spec.path));
        let br = if f.duration > 0.0 && f.duration.is_finite() && f.size > 0 {
            format!("{} kb/s", (f.size as f64 * 8.0 / f.duration / 1000.0).round() as i64)
        } else {
            "N/A".into()
        };
        eprintln!("  Duration: {}, start: {:.6}, bitrate: {br}", hms(f.duration), f.start_time);
        for (si, s) in f.streams.iter().enumerate() {
            match &s.info {
                PadInfo::V(v) => {
                    let fps = v.fps.f();
                    eprintln!(
                        "  Stream #{i}:{si}: Video: {}, {}({}), {}x{}, SAR {}:{}, {} fps, {} tbr, {} tbn",
                        s.codec,
                        v.pix.name(),
                        if v.full_range { "pc" } else { "tv" },
                        v.w,
                        v.h,
                        v.sar.num.max(1),
                        v.sar.den.max(1),
                        g2(fps),
                        g2(fps),
                        tbn(v.tb)
                    )
                }
                PadInfo::A(a) => eprintln!("  Stream #{i}:{si}: Audio: {}, {} Hz, {}, fltp", s.codec, a.rate, layout(a.channels)),
            }
        }
    }
}

fn g2(x: f64) -> String {
    if (x - x.round()).abs() < 1e-9 {
        format!("{}", x.round() as i64)
    } else {
        format!("{x:.2}")
    }
}

fn tbn(tb: Q) -> String {
    let r = tb.den as f64 / tb.num.max(1) as f64;
    if r >= 1000.0 && (r % 1000.0) == 0.0 {
        format!("{}k", r as i64 / 1000)
    } else {
        g2(r)
    }
}

pub fn layout(c: usize) -> String {
    match c {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} channels"),
    }
}

/// The tags of one output: the first input's, changed by `-map_metadata` and `-metadata`.
/// `copied`: a stream copy, which keeps each track's own language by itself.
struct Tags {
    /// The file's.
    global: Vec<(String, String)>,
    /// `-map_metadata -1`: nothing of the source is kept.
    none: bool,
}

/// `(k, v)` set over `tags`, keys without case; an empty value removes the key.
fn set_tag(tags: &mut Vec<(String, String)>, k: &str, v: &str) {
    tags.retain(|t| !t.0.eq_ignore_ascii_case(k));
    if !v.is_empty() {
        tags.push((k.to_string(), v.to_string()));
    }
}

fn output_tags(job: &Job, o: &args::Output) -> Tags {
    let none = o.enc_opt("map_metadata", "g").or(o.enc_opt("map_metadata", "")) == Some("-1");
    let mut global = match job.inputs.first() {
        // A file with a container of its own, not raw pictures, a list or a generated source.
        Some(i) if i.format.is_none() && !none => crate::media::tags::global(std::path::Path::new(&i.path)),
        _ => vec![],
    };
    for (k, v) in &o.metadata {
        set_tag(&mut global, k, v);
    }
    Tags { global, none }
}

/// What `-metadata:s`, `-tag`, `-aspect`, `-brand` and `-video_track_timescale` say about an MP4.
/// `streams`: the output's streams in order, with their sources' tags.
fn container(o: &args::Output, tags: &Tags, streams: &[Stream], copied: bool) -> Result<crate::media::mux::Container> {
    use crate::media::mux::{Container, TrackTags};
    let cc = |v: &str, what: &str| -> Result<[u8; 4]> { v.as_bytes().try_into().map_err(|_| anyhow!("-{what} {v}: four characters are needed")) };
    // ISO 639-2, three lower-case letters; MP4 has no room for anything else.
    let lang3 = |l: &str| -> [u8; 3] { l.as_bytes().try_into().ok().filter(|l: &[u8; 3]| l.iter().all(u8::is_ascii_lowercase)).unwrap_or(*b"und") };
    let mut c = Container { meta: Some(tags.global.clone()), ..Default::default() };
    if let Some(v) = o.enc_opt("brand", "") {
        c.brand = Some(cc(v, "brand")?);
    }
    if let Some(v) = o.enc_opt("video_track_timescale", "") {
        c.video_timescale = match v.parse::<u32>() {
            Ok(0) => None,
            Ok(n) if n <= i32::MAX as u32 => Some(n),
            _ => bail!("The value for video_track_timescale was {v} which is not within 0 - {}", i32::MAX),
        };
    }
    c.audio_first = streams.first().is_some_and(|s| s.kind == 'a');
    for s in streams {
        let kind = s.kind;
        let t: &mut TrackTags = if kind == 'v' { &mut c.video } else { &mut c.audio };
        t.handler = s.handler.clone().filter(|_| !tags.none);
        // A copied track brings its language itself.
        t.language = match &s.language {
            _ if tags.none => Some(*b"und"),
            Some(l) => Some(lang3(l)),
            None if copied => None,
            None => Some(*b"und"),
        };
        for (_, k, v) in o.stream_metadata.iter().filter(|s| s.0.is_empty() || s.0.starts_with(kind)) {
            let text = Some(v.clone()).filter(|v| !v.is_empty());
            match k.to_ascii_lowercase().as_str() {
                "language" => t.language = Some(lang3(v)),
                "handler_name" | "handler" => t.handler = text,
                "title" => t.title = text,
                _ => {} // MP4 tracks hold no other tag (FFmpeg drops them too)
            }
        }
        for (_, spec, v) in o.enc.iter().filter(|e| e.0 == "tag") {
            if spec.is_empty() || spec.starts_with(kind) {
                t.fourcc = Some(cc(v, "tag")?);
            }
        }
        if let (true, 'v', Some(a)) = (copied, kind, &o.aspect) {
            let q = super::options::aspect(a)?;
            t.aspect = Some((q.num as u32, q.den as u32));
        }
    }
    Ok(c)
}

/// The same for a Matroska track.
fn stream_tags(o: &args::Output, tags: &Tags, s: &Stream) -> crate::media::mkvmux::StreamTags {
    let mut t = crate::media::mkvmux::StreamTags::default();
    if !tags.none {
        (t.language, t.title, t.other) = (s.language.clone(), s.title.clone(), s.tags.clone());
    }
    for (_, k, v) in o.stream_metadata.iter().filter(|m| m.0.is_empty() || m.0.starts_with(s.kind)) {
        let text = Some(v.clone()).filter(|v| !v.is_empty());
        match k.to_ascii_lowercase().as_str() {
            "language" => t.language = text,
            "title" => t.title = text,
            _ => set_tag(&mut t.other, k, v),
        }
    }
    t
}

/// One warning line for the options that were accepted and change nothing.
fn warn_without_effect(level: i32, what: &str) {
    if level >= WARNING {
        eprintln!("[retina] without effect here: {what}");
    }
}

/// Every file the command names for writing: none may be an input, under any name, and an
/// existing one is replaced only with -y (FFmpeg asks; without a terminal it refuses).
fn check_destinations(job: &Job) -> Result<()> {
    for o in &job.outputs {
        let fmt = output::format_of(o)?;
        // A numbered sequence reserves its concrete filenames as frames arrive.
        if !(fmt == Fmt::Null || fmt == Fmt::Image2 && output::is_pattern(&o.path)) {
            stage::reserve(&o.path)?;
        }
    }
    job.global.progress.iter().chain(&job.global.json).try_for_each(|p| stage::reserve(p))
}

/// The stretch of the source's timeline a copy keeps: start, length. Nothing: all of it.
fn copy_window(inp: &InFile, o: &args::Output) -> Option<(f64, Option<f64>)> {
    let i = &inp.spec;
    if [i.ss, i.sseof, i.t, i.to, o.ss, o.t, o.to].iter().all(|x| x.is_none()) {
        return None;
    }
    // An output seek consumes part of the input window, even with no output duration.
    let window = input::window(inp, false);
    let start = window.from + o.ss.unwrap_or(0.0);
    let end = window.to.min(start + recording_time(o).unwrap_or(f64::INFINITY));
    Some((start, end.is_finite().then_some(end - start)))
}

/// One stream copied into an MP4 whose other stream is encoded: note where its packets are.
fn beside_encoded(job: &Job, files: &[InFile], o: &args::Output, of: &mut OutFile, media: Media, feed: Feed) -> Result<()> {
    let (c, other) = if media == Media::Video { ("-c:v copy", "-c:v libx264") } else { ("-c:a copy", "-c:a aac") };
    let no = |why: &str| Err(args::unsupported(format!("{c} beside an encoded stream: {why}; re-encode it ({other})")));
    let Feed::Stream(f, _) = feed else { return no("a filter's output has no packets to copy") };
    let inp = &files[f];
    if of.fmt != Fmt::Mp4 {
        return no("the packets are copied into MP4 only");
    }
    if !matches!(inp.kind, input::Kind::Container { .. }) {
        return no("this input's packets are not copied");
    }
    if (media == Media::Video && (o.vf.is_some() || o.size.is_some())) || (media == Media::Audio && o.af.is_some()) {
        bail!("Filtergraph was specified for a stream that is copied ({c}): filtering and streamcopy cannot be used together");
    }
    let path = std::path::PathBuf::from(&inp.spec.path);
    let window = copy_window(inp, o);
    if media == Media::Video {
        // The picture's own cut is the edit engine's work.
        if window.is_some() || o.frames_v.is_some() || o.fs.is_some() || job.inputs.iter().any(|i| i.ss.is_some() || i.sseof.is_some()) {
            return no("only whole tracks (no -ss, -t, -to, -frames or -fs)");
        }
        of.copy_video = Some(path);
    } else {
        if inp.spec.sseof.is_some() {
            return no("an input -sseof is not supported");
        }
        // Packet selection uses a time window, not the encoded picture's final length.
        if o.shortest || o.frames_v.is_some() || o.frames_a.is_some() || o.fs.is_some() {
            return Err(args::unsupported(
                "-c:a copy beside encoded video does not support -shortest, -frames or -fs. Use -c:a aac and add -shortest to end audio with the video",
            ));
        }
        of.copy_window = window;
        of.copy_audio = Some(path);
    }
    Ok(())
}

/// Run one job. Returns the process exit code.
pub fn run(mut job: Job) -> Result<()> {
    let t0 = Instant::now();
    let level = job.global.level;
    if !job.global.hide_banner && level >= INFO {
        eprintln!("retina version {} (an FFmpeg-compatible command line; does not link or call FFmpeg)", env!("CARGO_PKG_VERSION"));
    }
    if !job.global.without_effect.is_empty() {
        warn_without_effect(level, &job.global.without_effect.join(", "));
    }
    if !job.global.trailing.is_empty() && level >= WARNING {
        eprintln!("Trailing option(s) found in the command: {} (an option goes before the file it is for)", job.global.trailing.join(" "));
    }
    // Whole files on standard input are kept until the job ends.
    let mut spooled = vec![];
    for i in &mut job.inputs {
        if let Some(s) = input::spool(i)? {
            i.path = s.path().to_string_lossy().into_owned();
            spooled.push(s);
        }
    }
    if job.outputs.is_empty() {
        // `ffmpeg -i FILE`: the summary people and scripts read, then the error.
        for (k, i) in job.inputs.iter().enumerate() {
            let file = input::open(i).map_err(|e| opening(e, &i.path))?;
            if level >= INFO {
                match (&i.format, super::probe::summary(k, &i.path)) {
                    (None, Ok(text)) => eprint!("{text}"),
                    _ => print_inputs_from(k, std::slice::from_ref(&file)),
                }
            }
        }
        bail!("At least one output file must be specified");
    }
    let copies = |o: &args::Output| o.codecs.iter().any(|(_, c)| c == "copy");
    let files = job
        .inputs
        .iter()
        .map(|i| match input::open(i) {
            // A stream copy reads files whose pictures cannot be decoded here.
            Err(e) if job.outputs.iter().all(copies) => input::listed(i).ok_or(e),
            r => r,
        })
        .zip(&job.inputs)
        .map(|(r, i)| r.map_err(|e| opening(e, &i.path)))
        .collect::<Result<Vec<InFile>>>()?;
    // Before any way of running the job: no output is an input, none is replaced unasked.
    let _scope = stage::begin(&files, job.global.overwrite);
    for script in &job.global.scripts {
        stage::auxiliary(std::path::Path::new(script))?;
    }
    check_destinations(&job)?;
    for i in job.inputs.iter().filter(|i| i.format.as_deref() == Some("lavfi") && level >= WARNING) {
        let name = i.path.split('=').next().unwrap_or("");
        if matches!(name, "testsrc" | "testsrc2" | "smptebars" | "rgbtestsrc") {
            eprintln!("[retina] {name}: a moving test card of Retina's own, not FFmpeg's picture");
        }
    }
    drop(super::filters::take_notes());
    // What each output holds, then its options resolved against those streams.
    let mut graph = complex(&job, &files)?;
    let mut feeds = vec![];
    for (oi, o) in job.outputs.iter_mut().enumerate() {
        let f = graph.streams(&files, oi, o)?;
        let (resolved, unused) = o.for_streams(&described(&files, &f))?;
        if !unused.is_empty() && level >= WARNING {
            eprintln!("[retina] no stream of the output matches: {}", unused.join(", "));
        }
        *o = resolved;
        if f.iter().any(|(media, _)| o.copied(*media)) {
            // Packet cuts use elapsed time from the input seek. Absolute timestamps
            // would select a different interval in the encoder graph.
            if job.copyts && f.iter().any(|(_, feed)| matches!(feed, Feed::Stream(i, _) if copy_window(&files[*i], o).is_some())) {
                return Err(args::unsupported("stream copy with a time cut and -copyts: omit -copyts or re-encode"));
            }
            // A negative output seek cannot restore excluded packets. Rebase the
            // encoder and packet cutter together, keeping the requested end.
            if let Some(ss) = o.ss.filter(|ss| *ss < 0.0) {
                o.ss = Some(0.0);
                o.t = o.t.map(|t| t + ss);
                if recording_time(o).is_some_and(|t| t <= 0.0) {
                    bail!("{}: empty intersection of input and output time windows", o.path);
                }
            }
        }
        feeds.push(f);
    }
    // A fully copied file always goes through the edit engine, even when
    // another output needs the graph. Keep output indices in command order.
    let mut packet_copies = std::collections::BTreeMap::new();
    let mut outs: Vec<OutFile> = vec![];
    for (index, (o, feeds)) in job.outputs.iter().zip(&mut feeds).enumerate() {
        let fmt = output::format_of(o)?;
        let copied = feeds.iter().all(|(m, _)| o.copied(*m));
        if copied && fmt != Fmt::Mp4 {
            return Err(args::unsupported(format!(
                "stream copy into {} is not supported: Retina copies packets into .mp4, .m4a and .mov; re-encode instead",
                o.path
            )));
        }
        let mut of = OutFile::new(o.clone(), fmt, described(&files, feeds))?;
        of.level = level;
        if copied {
            let copy = Some(super::options::Enc::Copy);
            if let Some(w) = super::options::check(&o.enc, super::options::Encoders { video: copy, audio: copy })? {
                warn_without_effect(level, &w);
            }
            packet_copies.insert(index, std::mem::take(feeds));
            outs.push(of);
            continue;
        }
        for &(media, feed) in feeds.iter() {
            if o.copied(media) {
                beside_encoded(&job, &files, o, &mut of, media, feed)?;
            } else if let (Media::Video, Some(c)) = (media, o.codec(media)) {
                output::video_codec_ok(fmt, c)?;
            }
        }
        // A copied picture does not go through the graph.
        feeds.retain(|(m, _)| !(*m == Media::Video && o.copied(*m)));
        if let Some(w) = of.without_effect()? {
            warn_without_effect(level, &w);
        }
        outs.push(of);
    }
    let mut g = if packet_copies.len() == outs.len() {
        graph.g
    } else {
        if job.inputs.iter().any(|i| i.format.as_deref() == Some("concat") && (i.ss.is_some() || i.t.is_some() || i.to.is_some() || i.sseof.is_some())) {
            return Err(args::unsupported("-ss/-t/-to on a concat list input are not supported: cut on the output side"));
        }
        if level >= INFO {
            print_inputs(&files);
        }
        build(&job, &files, graph.g, feeds, &mut outs)?
    };
    for n in super::filters::take_notes().into_iter().filter(|_| level >= WARNING) {
        eprintln!("[retina] {n}");
    }
    // FFmpeg keeps it where the encoder takes it (not JPEG), unless told otherwise.
    let less = |s: &OStream| {
        let o = &outs[s.file];
        let jpeg = o.fmt == Fmt::Image2 && !o.spec.path.to_ascii_lowercase().ends_with(".png");
        match &s.info {
            Some(PadInfo::V(i)) if matches!(o.fmt, Fmt::Mp4 | Fmt::Mkv | Fmt::Webm | Fmt::Image2) && !jpeg && o.spec.pix_fmt.is_none() => i.reduced(),
            _ => None,
        }
    };
    if let Some(what) = g.outs.iter().find_map(less).filter(|_| level >= WARNING) {
        eprintln!("[retina] the source is {what}; Retina keeps 8 bits a sample, and 4:2:0");
    }
    // -shortest with a copied picture: the sound ends where the picture does.
    for (k, of) in outs.iter().enumerate().filter(|(_, o)| o.spec.shortest) {
        if let Some(end) = of.copied_video_end()? {
            g.outs.iter_mut().filter(|s| s.file == k).for_each(|s| s.limit = end);
        }
    }
    // The job is valid: open the outputs, each under a temporary name.
    for of in &mut outs {
        of.stage()?;
    }
    let done = encode(&job, &files, &mut g, &mut outs, &packet_copies, t0);
    let staged: Vec<stage::Staged> = outs.iter_mut().flat_map(|o| std::mem::take(&mut o.staged)).collect();
    // Every writer is closed before its file gets its name.
    drop((outs, g));
    match done {
        Ok(()) => stage::commit(staged),
        Err(e) => Err(stage::user_names(e, &staged)),
    }
}

/// Run a job whose graph is built and whose outputs are staged.
fn encode(
    job: &Job,
    files: &[InFile],
    g: &mut Graph,
    outs: &mut [OutFile],
    copies: &std::collections::BTreeMap<usize, Vec<(Media, Feed)>>,
    t0: Instant,
) -> Result<()> {
    let level = job.global.level;
    let reporting = job.global.progress.is_some() || job.global.json.is_some() || (job.global.stats && level >= INFO && copies.len() != outs.len());
    let mut out_t = 0.0_f64;
    let mut total_bytes = 0u64;
    for (&index, feeds) in copies {
        let of = &mut outs[index];
        let o = &of.spec;
        let c = container(o, &output_tags(job, o), &of.sources, true)?;
        crate::media::mux::with_container(c, || copy_streams(files, feeds, o, &of.path))?;
        if reporting {
            out_t = out_t.max(mp4_stats(of)?);
            total_bytes += of.bytes;
        }
    }
    if copies.len() == outs.len() {
        return finish_reports(job, outs, g, out_t, t0.elapsed().as_secs_f64());
    }
    // Start the encoders.
    for os in &g.outs {
        let of = &mut outs[os.file];
        match os.info.as_ref().ok_or_else(|| anyhow!("an output stream got no format"))? {
            // A frame sync hands the encoder its frames on its own ticks (1/rate, FFmpeg's
            // encoder time base), so their times are not rounded to the source's time base.
            PadInfo::V(v) => match &os.vsync {
                Some(vs) => of.start_video(&crate::ff::filter::VInfo { tb: vs.tb, ..v.clone() })?,
                None => of.start_video(v)?,
            },
            PadInfo::A(a) => of.start_audio(a)?,
        }
    }
    if level >= INFO {
        eprintln!("Stream mapping:");
        for (i, os) in g.outs.iter().enumerate() {
            eprintln!("  {} -> #{}:{i}", os.from, os.file);
        }
        for (i, of) in outs.iter().enumerate() {
            eprintln!("Output #{i}, {}, to '{}':", of.fmt.name(), of.spec.path);
            for os in g.outs.iter().filter(|o| o.file == i) {
                match os.info.as_ref().unwrap() {
                    PadInfo::V(v) => eprintln!("  Stream #{i}: Video: {}x{}, {} fps", v.w, v.h, g2(v.fps.f())),
                    PadInfo::A(a) => eprintln!("  Stream #{i}: Audio: {} Hz, {}", of.encoded_rate(a.rate), layout(a.channels)),
                }
            }
        }
    }
    execute(g, files, outs, job.copyts)?;
    // -shortest: the audio of a file ends where its video ended.
    for (k, of) in outs.iter_mut().enumerate() {
        if of.spec.shortest {
            let v_end = g.outs.iter().filter(|o| o.file == k && o.media == Media::Video).map(|o| o.last_t).fold(f64::INFINITY, f64::min);
            if v_end.is_finite() {
                of.audio_end = Some(v_end);
            }
        }
    }
    for (index, of) in outs.iter_mut().enumerate() {
        if copies.contains_key(&index) {
            continue;
        }
        let spec = of.spec.clone();
        if !matches!(of.fmt, Fmt::Mp4 | Fmt::Mkv | Fmt::Webm | Fmt::Wav | Fmt::Flac | Fmt::Ogg) {
            total_bytes += of.finish()?;
            continue;
        }
        let tags = output_tags(job, &spec);
        for s in of.sources.clone() {
            *(if s.kind == 'v' { &mut of.video_tags } else { &mut of.audio_tags }) = stream_tags(&spec, &tags, &s);
        }
        of.spec.metadata = tags.global.clone();
        let c = container(&spec, &tags, &of.sources, false)?;
        total_bytes += crate::media::mux::with_container(c, || of.finish())?;
        if reporting && use_mp4_stats(of) {
            out_t = out_t.max(mp4_stats(of)?);
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let (hw_used, hw_notes) = (crate::media::hwdec::used(), crate::media::hwdec::notes());
    // At -v verbose (40): FFmpeg prints nothing like it at the default level.
    if level >= 40 {
        for n in &hw_notes {
            eprintln!("[hwaccel] {n}");
        }
        if !hw_used.is_empty() {
            eprintln!("[hwaccel] decoded with {}", hw_used.join(", "));
        }
    }
    let vframes: u64 = outs.iter().map(|o| o.v_frames).sum();
    // A muxer can trim audio after the graph has delivered it. In that case
    // use only the final index for both counts and elapsed media time.
    let out_t = g.outs.iter().filter(|o| !use_mp4_stats(&outs[o.file])).map(|o| o.last_t).fold(out_t, f64::max);
    if job.global.stats && level >= INFO {
        let size = if total_bytes > 0 { format!("{:8}KiB", total_bytes / 1024) } else { "N/A".into() };
        eprintln!(
            "frame={vframes:5} fps={:3.0} q=-0.0 Lsize={size} time={} bitrate=N/A speed={:.3}x elapsed={}",
            vframes as f64 / elapsed.max(1e-3),
            hms(out_t),
            out_t / elapsed.max(1e-3),
            {
                let ms = (elapsed * 100.0).round() as u64;
                format!("{}:{:02}:{:02}.{:02}", ms / 360000, ms / 6000 % 60, ms / 100 % 60, ms % 100)
            }
        );
    }
    finish_reports(job, outs, g, out_t, elapsed)
}

#[derive(serde::Serialize)]
struct OutputStats<'a> {
    path: &'a str,
    format: &'static str,
    video_frames: u64,
    audio_samples: u64,
    bytes: u64,
}

/// Both the graph and the stream-copy path finish their reports before commit.
fn finish_reports(job: &Job, outs: &[OutFile], g: &mut Graph, out_t: f64, elapsed: f64) -> Result<()> {
    if let Some(p) = &job.global.progress {
        let vframes: u64 = outs.iter().map(|o| o.v_frames).sum();
        let total_bytes: u64 = outs.iter().map(|o| o.bytes).sum();
        let text = format!(
            "frame={vframes}\nfps={:.2}\nout_time_us={}\nout_time={}\ntotal_size={total_bytes}\nspeed={:.3}x\nprogress=end\n",
            vframes as f64 / elapsed.max(1e-3),
            (out_t * 1e6) as i64,
            hms(out_t),
            out_t / elapsed.max(1e-3)
        );
        stage::report(p, &text)?;
    }
    if let Some(p) = &job.global.json {
        let outputs = outs
            .iter()
            .map(|o| OutputStats { path: &o.spec.path, format: o.fmt.name(), video_frames: o.v_frames, audio_samples: o.a_samples, bytes: o.bytes })
            .collect::<Vec<_>>();
        let events = g.json.take().unwrap_or_default();
        let (hw_used, hw_notes) = (crate::media::hwdec::used(), crate::media::hwdec::notes());
        let v = serde_json::json!({"events": events, "outputs": outputs, "elapsed_s": elapsed,
            "hwaccel": {"used": hw_used, "notes": hw_notes}});
        stage::report(p, &serde_json::to_string_pretty(&v)?)?;
    }
    Ok(())
}

/// The pad index of the executor's own "resume the backlog" entries (see [`Filter::backlog`]).
const RESUME: usize = usize::MAX;

fn deliver(g: &mut Graph, outs: &mut [OutFile], start: Dest, frame: Option<Frame>) -> Result<()> {
    let mut q: VecDeque<(Dest, Option<Frame>)> = VecDeque::new();
    q.push_back((start, frame));
    while let Some((d, f)) = q.pop_front() {
        match d {
            Dest::Out(o) => {
                let os = &mut g.outs[o];
                if os.done {
                    continue;
                }
                let Some(f) = f else {
                    // CFR repeats the last frame at the end as FFmpeg does (its recent repeats).
                    if os.vsync.is_some() {
                        vsync_write(os, outs, None)?;
                    }
                    os.done = true;
                    // -shortest: the other streams of the file end where this one ended.
                    let (file, end) = (os.file, os.last_t);
                    if outs[file].spec.shortest {
                        for (k, other) in g.outs.iter_mut().enumerate() {
                            if k != o && other.file == file {
                                other.limit = other.limit.min(end);
                            }
                        }
                    }
                    continue;
                };
                let file = os.file;
                match f {
                    Frame::V(mut v) => {
                        if let Some(PadInfo::V(i)) = &os.info {
                            // -shortest: video past the end of a stream that ended is not written.
                            if v.pts as f64 * i.tb.f() >= os.limit {
                                os.done = true;
                                continue;
                            }
                            if os.vsync.is_none() {
                                os.last_t = os.last_t.max((v.pts + v.dur) as f64 * i.tb.f());
                            }
                            // Output -ss: the file's timeline starts there (FFmpeg subtracts
                            // the output start time from every timestamp).
                            if let Some(ss) = outs[file].spec.ss {
                                v.pts -= (ss / i.tb.f()).round() as i64;
                            }
                            // Without a frame sync, the encoder's recording-time check here (the
                            // sync applies it on its own ticks).
                            if os.vsync.is_none() && recording_time(&outs[file].spec).is_some_and(|d| past_recording_time(v.pts as f64 * i.tb.f(), i.fps, d)) {
                                os.done = true;
                                continue;
                            }
                        }
                        if os.vsync.is_some() {
                            // The output's frame sync drops or repeats it (and counts -frames:v).
                            vsync_write(os, outs, Some(v))?;
                            let of = &outs[file];
                            if of.spec.fs.is_some_and(|lim| of.size_so_far() >= lim) {
                                g.outs.iter_mut().filter(|o| o.file == file).for_each(|o| o.done = true);
                            }
                            continue;
                        }
                        let of = &mut outs[file];
                        of.video_frame(v)?;
                        os.frames += 1;
                        let limit = of.spec.frames_v;
                        let single_image = of.fmt == Fmt::Image2 && !output::is_pattern(&of.spec.path) && !of.spec.update && limit.is_none();
                        if limit.is_some_and(|n| os.frames >= n) {
                            os.done = true;
                        }
                        if single_image && os.frames >= 1 && false {
                            os.done = true;
                        }
                    }
                    Frame::A(mut a) => {
                        let of = &mut outs[file];
                        if let Some(PadInfo::A(i)) = &os.info {
                            if a.pts as f64 * i.tb.f() >= os.limit {
                                os.done = true;
                                continue;
                            }
                            // -t without -ss: FFmpeg's encoder drops each frame that starts at or
                            // after -t on the output timeline (check_recording_time). Its frames are
                            // the encoder's (AAC 1024 samples from the first one) or, for PCM, the
                            // ones that arrive.
                            if let (Some(t), None) = (of.spec.t, of.spec.ss) {
                                let start = a.pts as f64 * i.tb.f();
                                let first = *os.first_t.get_or_insert(start);
                                match of.audio_frame_size(i.rate) {
                                    Some(n) => {
                                        let frames = ((t - first) * i.rate as f64 / n as f64 - 1e-9).ceil().max(0.0);
                                        let end = first + frames * n as f64 / i.rate as f64;
                                        let keep = ((end - start) * i.rate as f64).round();
                                        if keep <= 0.0 {
                                            os.done = true;
                                            continue;
                                        }
                                        if (keep as usize) < a.samples() {
                                            a.data.truncate(keep as usize * a.channels.max(1));
                                            os.done = true;
                                        }
                                    }
                                    None if start >= t - 1e-9 => {
                                        os.done = true;
                                        continue;
                                    }
                                    None => {}
                                }
                            }
                            // -shortest: the frame that crosses the end is cut there.
                            if os.limit.is_finite() {
                                let keep = ((os.limit - a.pts as f64 * i.tb.f()) * i.rate as f64).round().max(0.0) as usize;
                                if keep < a.samples() {
                                    a.data.truncate(keep * a.channels.max(1));
                                    os.done = true;
                                }
                            }
                            os.last_t = os.last_t.max((a.pts + a.samples() as i64) as f64 * i.tb.f());
                            if let Some(ss) = of.spec.ss {
                                a.pts -= (ss / i.tb.f()).round() as i64;
                            }
                        }
                        of.audio_frame(a)?;
                        os.frames += 1;
                        if of.spec.frames_a.is_some_and(|n| os.frames >= n) {
                            os.done = true;
                        }
                    }
                }
                // -fs: the file stops once it reaches the size (FFmpeg checks after each packet).
                let of = &outs[file];
                if of.spec.fs.is_some_and(|lim| of.size_so_far() >= lim) {
                    g.outs.iter_mut().filter(|o| o.file == file).for_each(|o| o.done = true);
                }
            }
            Dest::Node(n, pad) => {
                let mut emitted: Vec<(usize, Frame)> = vec![];
                let level = g.level;
                if pad == RESUME && !g.nodes[n].out_links.iter().flatten().any(|dd| wanted(g, *dd, 0)) {
                    // Nothing downstream takes the rest of the burst (-t was reached).
                    if !g.nodes[n].finished && g.nodes[n].ended.iter().all(|e| *e) {
                        let links = g.nodes[n].out_links.clone();
                        finish_node(g, n, &links, &mut q)?;
                    }
                    continue;
                }
                let node = &mut g.nodes[n];
                if node.finished {
                    continue;
                }
                {
                    let mut ctx = Ctx { out: &mut emitted, label: &node.label, addr: node.addr, class: &node.class, level, json: g.json.as_mut() };
                    match f {
                        _ if pad == RESUME => node.filter.resume(&mut ctx)?,
                        Some(fr) => node.filter.push(pad, fr, &mut ctx)?,
                        None => {
                            if !node.ended[pad] {
                                node.ended[pad] = true;
                                let t = node.ends[pad].filter(|_| !node.ends_with_last);
                                node.filter.ends_at(pad, t);
                                node.filter.eof(pad, &mut ctx)?;
                            }
                        }
                    }
                }
                let all_ended = node.ended.iter().all(|e| *e);
                let links = node.out_links.clone();
                for (o, fr) in emitted {
                    if let Some(dd) = links.get(o).copied().flatten() {
                        q.push_back((dd, Some(fr)));
                    }
                }
                // More of this burst once the chunk above went downstream; the node finishes
                // (below) only after its backlog is empty.
                if g.nodes[n].filter.backlog() {
                    q.push_back((Dest::Node(n, RESUME), None));
                    continue;
                }
                // A generator (loop, tpad: `pending`) keeps running after its inputs ended and
                // is pulled by the executor; a filter that goes on producing without announcing
                // its frames (apad) becomes a generator of `pump_gens` here.
                if all_ended && !g.nodes[n].finished && g.nodes[n].gen_t.is_none() && g.nodes[n].filter.pending().is_none() {
                    if links.iter().flatten().any(|dd| wanted(g, *dd, 0)) {
                        let mut emitted: Vec<(usize, Frame)> = vec![];
                        let node = &mut g.nodes[n];
                        let more = {
                            let mut ctx = Ctx { out: &mut emitted, label: &node.label, addr: node.addr, class: &node.class, level, json: g.json.as_mut() };
                            node.filter.pull(&mut ctx)?
                        };
                        if more {
                            node.gen_t = Some(frame_end(&node.outputs, &emitted).unwrap_or(0.0));
                            for (o, fr) in emitted {
                                if let Some(dd) = links.get(o).copied().flatten() {
                                    q.push_back((dd, Some(fr)));
                                }
                            }
                            continue;
                        }
                    }
                    finish_node(g, n, &links, &mut q)?;
                }
            }
        }
    }
    Ok(())
}

/// Where the last of `emitted` ends, in seconds.
fn frame_end(outputs: &[PadInfo], emitted: &[(usize, Frame)]) -> Option<f64> {
    let (o, f) = emitted.last()?;
    Some(match (f, outputs.get(*o)) {
        (Frame::A(a), Some(PadInfo::A(i))) => (a.pts + a.samples() as i64) as f64 * i.tb.f(),
        (Frame::V(v), Some(PadInfo::V(i))) => (v.pts + v.dur.max(1)) as f64 * i.tb.f(),
        _ => 0.0,
    })
}

/// Generators (filters producing after their inputs ended) up to time `until`: each pulled
/// while something downstream wants frames, then finished. Errors when one would go on far past
/// the inputs (`horizon`): apad without a length and nothing to stop the output.
fn pump_gens(g: &mut Graph, outs: &mut [OutFile], until: f64, horizon: f64) -> Result<()> {
    // The one that is furthest behind goes first: with -shortest, the end of one stops another.
    let behind = |g: &Graph| (0..g.nodes.len()).filter_map(|n| Some((g.nodes[n].gen_t?, n))).min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    while let Some((t, n)) = behind(g).filter(|(t, _)| *t <= until) {
        let links = g.nodes[n].out_links.clone();
        let level = g.level;
        let mut more = false;
        let mut emitted: Vec<(usize, Frame)> = vec![];
        if links.iter().flatten().any(|dd| wanted(g, *dd, 0)) {
            // An output with a length or a number of frames stops it by itself.
            let ends =
                |of: &OutFile| of.spec.t.is_some() || of.spec.to.is_some() || of.spec.fs.is_some() || of.spec.frames_v.is_some() || of.spec.frames_a.is_some();
            if t > horizon && g.nodes[n].filter.endless() && g.outs.iter().any(|o| !o.done && !ends(&outs[o.file])) {
                bail!(
                    "{} pads without end and nothing stops the output: give it a length (apad=pad_dur=2 or whole_dur=10), give the output one (-t), or use -shortest beside a stream that ends",
                    g.nodes[n].label
                );
            }
            let node = &mut g.nodes[n];
            let mut ctx = Ctx { out: &mut emitted, label: &node.label, addr: node.addr, class: &node.class, level, json: g.json.as_mut() };
            more = node.filter.pull(&mut ctx)?;
        }
        let node = &mut g.nodes[n];
        node.gen_t = if more { Some(frame_end(&node.outputs, &emitted).unwrap_or(t).max(t)) } else { None };
        for (o, fr) in emitted {
            if let Some(dd) = links.get(o).copied().flatten() {
                deliver(g, outs, dd, Some(fr))?;
            }
        }
        if !more {
            let mut q = VecDeque::new();
            finish_node(g, n, &links, &mut q)?;
            while let Some((d, f)) = q.pop_front() {
                deliver(g, outs, d, f)?;
            }
        }
    }
    Ok(())
}

/// Write a frame through the output's frame sync: dropped, written, or repeated (each copy
/// written as it is made). `None`: the end of the stream.
fn vsync_write(os: &mut OStream, outs: &mut [OutFile], v: Option<VFrame>) -> Result<()> {
    let Some(PadInfo::V(i)) = os.info.clone() else { return Ok(()) };
    let in_tb = i.tb;
    let Some(mut vs) = os.vsync.take() else { return Ok(()) };
    let (prev, nb) = match &v {
        Some(v) => vs.plan(v.pts, v.dur, in_tb),
        None if vs.cfr => {
            let mut h = vs.hist;
            h.sort_unstable();
            (h[1], h[1])
        }
        None => (0, 0),
    };
    // The output's recording time also bounds what the sync writes (repeats included).
    let limit = recording_time(&outs[os.file].spec);
    for k in 0..nb {
        if os.done {
            break;
        }
        // -t, and -shortest's end (a stream of the file that already ended).
        let at = vs.next as f64 * vs.tb.f();
        if limit.is_some_and(|t| at >= t - 1e-9) || at >= os.limit - 1e-9 {
            os.done = true;
            break;
        }
        let src = if k < prev { vs.last.as_ref().or(v.as_ref()) } else { v.as_ref() };
        let Some(src) = src else { break };
        let mut c = src.clone();
        // In the encoder's time base (`start_video` was given it).
        c.pts = vs.next;
        c.dur = 1;
        // The end on the input's timeline (-shortest compares the streams there).
        os.last_t = os.last_t.max((rescale(vs.next + vs.offset, vs.tb, in_tb) + rescale(1, vs.tb, in_tb).max(1)) as f64 * in_tb.f());
        vs.next += 1;
        vs.written += 1;
        outs[os.file].video_frame(c)?;
        os.frames += 1;
        if outs[os.file].spec.frames_v.is_some_and(|n| os.frames >= n) {
            os.done = true;
        }
        // -fs here too: frames written by the frame-rate sync count against the size.
        if outs[os.file].spec.fs.is_some_and(|lim| outs[os.file].size_so_far() >= lim) {
            os.done = true;
            break;
        }
    }
    if let Some(v) = v {
        vs.last = Some(v);
    }
    os.vsync = Some(vs);
    Ok(())
}

/// Run a node's `finish` and close its outputs (frames and end-of-stream go into `q`).
/// Note when the stream into `d` ends; its end is delivered after it.
fn set_end(g: &mut Graph, d: Dest, t: Option<End>) {
    if let Dest::Node(n, pad) = d {
        g.nodes[n].ends[pad] = t;
    }
}

fn finish_node(g: &mut Graph, n: usize, links: &[Option<Dest>], q: &mut VecDeque<(Dest, Option<Frame>)>) -> Result<()> {
    let level = g.level;
    let mut emitted: Vec<(usize, Frame)> = vec![];
    let node = &mut g.nodes[n];
    node.finished = true;
    {
        let mut ctx = Ctx { out: &mut emitted, label: &node.label, addr: node.addr, class: &node.class, level, json: g.json.as_mut() };
        node.filter.finish(&mut ctx)?;
    }
    for (o, fr) in emitted {
        if let Some(dd) = links.get(o).copied().flatten() {
            q.push_back((dd, Some(fr)));
        }
    }
    let node = &mut g.nodes[n];
    let end = node.filter.end_time(&node.ends);
    for dd in links.iter().flatten() {
        set_end(g, *dd, end);
        q.push_back((*dd, None));
    }
    Ok(())
}

/// A generator's next frame (`pull`), or its end when nothing wants it any more.
fn pull_node(g: &mut Graph, outs: &mut [OutFile], n: usize) -> Result<()> {
    let mut q: VecDeque<(Dest, Option<Frame>)> = VecDeque::new();
    let links = g.nodes[n].out_links.clone();
    if !links.iter().flatten().any(|d| wanted(g, *d, 0)) {
        finish_node(g, n, &links, &mut q)?;
    } else {
        let level = g.level;
        let mut emitted: Vec<(usize, Frame)> = vec![];
        {
            let node = &mut g.nodes[n];
            let mut ctx = Ctx { out: &mut emitted, label: &node.label, addr: node.addr, class: &node.class, level, json: g.json.as_mut() };
            let _more = node.filter.pull(&mut ctx)?;
        }
        for (o, fr) in emitted {
            if let Some(dd) = links.get(o).copied().flatten() {
                q.push_back((dd, Some(fr)));
            }
        }
        if g.nodes[n].filter.pending().is_none() && g.nodes[n].ended.iter().all(|e| *e) {
            finish_node(g, n, &links, &mut q)?;
        }
    }
    for (d, f) in q {
        deliver(g, outs, d, f)?;
    }
    Ok(())
}

/// Generators ready to run: (node, time of their next frame).
fn generators(g: &Graph) -> Vec<(usize, f64)> {
    g.nodes.iter().enumerate().filter(|(_, n)| !n.finished && !n.hoisted && n.configured).filter_map(|(i, n)| n.filter.pending().map(|t| (i, t))).collect()
}

/// Whether every path from `d` ends at a filter input that does not want frames yet.
fn waiting(g: &Graph, d: Dest, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    match d {
        Dest::Out(_) => false,
        Dest::Node(n, pad) => {
            let node = &g.nodes[n];
            if node.finished {
                return false;
            }
            if !node.filter.wants(pad) {
                return true;
            }
            node.in_media.len() == 1 && node.out_links.iter().any(|l| l.is_some()) && node.out_links.iter().flatten().all(|dd| waiting(g, *dd, depth + 1))
        }
    }
}

/// Whether anything downstream of `d` still wants frames.
fn wanted(g: &Graph, d: Dest, depth: usize) -> bool {
    if depth > 64 {
        return true;
    }
    match d {
        Dest::Out(o) => !g.outs[o].done,
        Dest::Node(n, pad) => {
            let node = &g.nodes[n];
            if node.finished || node.filter.done() || node.filter.closed(pad) {
                return false;
            }
            node.out_links.iter().flatten().any(|dd| wanted(g, *dd, depth + 1))
        }
    }
}

/// The size the first filter that touches a source's pictures scales them to, when only
/// picture-blind filters (select, fps, trim, setpts) come before it: the decoder may then
/// scale on the GPU first (a contact sheet's `select,scale=320:-2,tile`).
fn first_scale(g: &Graph, s: usize) -> Option<(usize, usize)> {
    let src = &g.sources[s];
    for &n in &src.head {
        let f = &g.nodes[n].filter;
        if let Some(t) = f.scales_to() {
            return Some(t);
        }
        if !f.picture_blind() {
            return None;
        }
    }
    if src.dests.len() != 1 {
        return None;
    }
    let mut d = src.dests[0];
    for _ in 0..64 {
        let Dest::Node(n, 0) = d else { return None };
        let node = &g.nodes[n];
        if node.in_media.len() != 1 {
            return None;
        }
        if let Some(t) = node.filter.scales_to() {
            return Some(t);
        }
        if !node.filter.picture_blind() || node.out_links.len() != 1 {
            return None;
        }
        d = node.out_links[0]?;
    }
    None
}

fn execute(g: &mut Graph, files: &[InFile], outs: &mut [OutFile], copyts: bool) -> Result<()> {
    let prescales: Vec<Option<(usize, usize)>> = (0..g.sources.len()).map(|s| first_scale(g, s)).collect();
    // Hoisted filters leave the graph for the decoder threads.
    let mut heads: Vec<input::Head> = vec![];
    // Bytes of a frame as the hoisted filters hand it over (what the decoder threads buffer).
    let head_bytes: Vec<usize> = g
        .sources
        .iter()
        .map(|s| match s.head.last().and_then(|&n| g.nodes[n].outputs.first()) {
            Some(PadInfo::V(v)) => match v.pix {
                Pix::Yuv420p => v.w * v.h * 3 / 2,
                Pix::Rgb24 => v.w * v.h * 3,
                Pix::Rgba => v.w * v.h * 4,
                Pix::Gray => v.w * v.h,
            },
            _ => 0,
        })
        .collect();
    for s in &g.sources {
        let mut h: input::Head = vec![];
        for &n in &s.head {
            let placeholder: Box<dyn Filter> = Box::new(Hoisted);
            h.push(std::mem::replace(&mut g.nodes[n].filter, placeholder));
        }
        if s.blind {
            h.push(Box::new(DropPixels));
        }
        heads.push(h);
    }
    let nsrc = g.sources.len();
    let keeps: Vec<Option<Vec<bool>>> = (0..nsrc).map(|i| plan_keep(g, files, outs, i, copyts)).collect();
    if g.level >= 40 {
        for (i, k) in keeps.iter().enumerate() {
            if let Some(k) = k {
                eprintln!("[plan] source {i}: {} of {} frames decoded", k.iter().filter(|x| **x).count(), k.len());
            }
        }
    }
    // A first filter that scores scene changes (select) gets the scores from its decoder.
    let scenes: Vec<bool> = (0..nsrc)
        .map(|i| {
            let s = &g.sources[i];
            match (s.dests.as_slice(), s.head.is_empty(), &files[s.file].kind) {
                ([Dest::Node(n, 0)], true, input::Kind::Container { .. }) if g.nodes[*n].in_media.len() == 1 => g.nodes[*n].filter.scene_from_source(),
                _ => false,
            }
        })
        .collect();
    std::thread::scope(|scope| -> Result<()> {
        let mut rx: Vec<Option<Receiver<Msg>>> = vec![];
        for (i, (((head, keep), prescale), scene)) in heads.into_iter().zip(keeps).zip(prescales).zip(scenes).enumerate() {
            let (tx, r) = sync_channel::<Msg>(8);
            let s = &g.sources[i];
            let f = &files[s.file];
            let used: Vec<usize> = g.sources.iter().filter(|x| x.file == s.file).map(|x| x.stream).collect();
            input::spawn(scope, f, s.stream, input::window(f, copyts), head, head_bytes[i], keep, prescale, scene, input::turn(f, &used), tx);
            rx.push(Some(r));
        }
        let mut pending: Vec<Option<Frame>> = (0..nsrc).map(|_| None).collect();
        // Where each source ends (its time base): the last frame's end so far, or what the
        // source said (`until`).
        let (mut src_end, mut until): (Vec<Option<i64>>, Vec<bool>) = (vec![None; nsrc], vec![false; nsrc]);
        // How far generators may run past the inputs (60 s) before endless padding is an error.
        let mut horizon = 60.0f64;
        let tb_of = |g: &Graph, s: usize| -> Q {
            match &files[g.sources[s].file].streams[g.sources[s].stream].info {
                PadInfo::V(v) => v.tb,
                PadInfo::A(a) => a.tb,
            }
        };
        loop {
            // Fill each live source's next frame.
            for s in 0..nsrc {
                if pending[s].is_some() || rx[s].is_none() {
                    continue;
                }
                // A source nothing wants any more stops decoding.
                let dests = g.sources[s].dests.clone();
                if !dests.iter().any(|d| wanted(g, *d, 0)) {
                    rx[s] = None;
                    for d in dests {
                        deliver(g, outs, d, None)?;
                    }
                    continue;
                }
                let mut msg = rx[s].as_ref().unwrap().recv();
                if let Ok(Msg::Until(t)) = msg {
                    (src_end[s], until[s]) = (Some(t), true);
                    msg = rx[s].as_ref().unwrap().recv();
                }
                for d in &dests {
                    set_end(g, *d, src_end[s].map(|t| (t, tb_of(g, s))));
                }
                match msg {
                    Ok(Msg::Until(_)) => unreachable!("sent once, first"),
                    Ok(Msg::F(f)) => {
                        if let (Frame::V(v), false) = (&f, until[s]) {
                            src_end[s] = Some(v.pts + v.dur.max(1));
                        }
                        pending[s] = Some(f)
                    }
                    Ok(Msg::End(r)) => {
                        rx[s] = None;
                        r?;
                        for d in dests {
                            deliver(g, outs, d, None)?;
                        }
                    }
                    Err(_) => {
                        rx[s] = None;
                        for d in dests {
                            deliver(g, outs, d, None)?;
                        }
                    }
                }
            }
            // The earliest pending frame goes first, from inputs a filter wants now (concat's
            // later segments wait); if every input waits, the earliest anyway.
            let mut pick: Option<(usize, f64)> = None;
            let ready: Vec<bool> = (0..nsrc).map(|s| pending[s].is_some() && !g.sources[s].dests.iter().all(|d| waiting(g, *d, 0))).collect();
            let any_ready = ready.iter().any(|r| *r);
            for s in 0..nsrc {
                if any_ready && !ready[s] {
                    continue;
                }
                if let Some(f) = &pending[s] {
                    let pts = match f {
                        Frame::V(v) => v.pts,
                        Frame::A(a) => a.pts,
                    };
                    let t = pts as f64 * tb_of(g, s).f();
                    if pick.is_none_or(|p| t < p.1) {
                        pick = Some((s, t));
                    }
                }
            }
            // Generators (apad) produce up to the next source frame.
            // The other generators below count too: tpad may still make pictures after the files
            // ended, and with -shortest their end is the sound's.
            let mut until = pick.map_or(f64::INFINITY, |p| p.1);
            for (n, t) in generators(g) {
                until = until.min(t);
                if !g.nodes[n].filter.endless() {
                    horizon = horizon.max(t + 60.0);
                }
            }
            pump_gens(g, outs, until, horizon)?;
            // Generators (sources inside the graph, loop, tpad) take their turn by time too.
            let gens: Vec<(usize, f64, bool)> =
                generators(g).into_iter().map(|(n, t)| (n, t, !g.nodes[n].out_links.iter().flatten().all(|d| waiting(g, *d, 0)))).collect();
            let gens_ready = gens.iter().any(|x| x.2);
            if !any_ready && gens_ready {
                // A generator is wanted while every file input waits: only generators go.
                pick = None;
            }
            let gen = gens.into_iter().filter(|x| x.2 || !(any_ready || gens_ready)).fold(None::<(usize, f64)>, |b, x| {
                if b.is_none_or(|b| x.1 < b.1) {
                    Some((x.0, x.1))
                } else {
                    b
                }
            });
            if let Some((n, t)) = gen {
                if pick.is_none_or(|p| t < p.1) {
                    pull_node(g, outs, n)?;
                    if g.outs.iter().all(|o| o.done) {
                        break;
                    }
                    continue;
                }
            }
            let Some((s, t)) = pick else { break };
            horizon = horizon.max(t + 60.0);
            let f = pending[s].take().unwrap();
            let dests = g.sources[s].dests.clone();
            // The last destination takes the frame itself: a 4K picture is 12 MB to copy.
            let mut f = Some(f);
            for (k, d) in dests.iter().enumerate() {
                let fr = if k + 1 == dests.len() { f.take() } else { f.clone() };
                deliver(g, outs, *d, fr)?;
            }
            if g.outs.iter().all(|o| o.done) {
                break;
            }
        }
        // Stop the decoders still running and close every stream.
        drop(rx);
        for s in 0..nsrc {
            for d in g.sources[s].dests.clone() {
                deliver(g, outs, d, None)?;
            }
        }
        pump_gens(g, outs, f64::INFINITY, horizon)?;
        // Generators nothing reads any more end too.
        loop {
            let left: Vec<usize> = (0..g.nodes.len()).filter(|&n| !g.nodes[n].finished && !g.nodes[n].hoisted && g.nodes[n].ended.iter().all(|e| *e)).collect();
            if left.is_empty() {
                break;
            }
            for n in left {
                let mut q = VecDeque::new();
                if !g.nodes[n].finished {
                    let links = g.nodes[n].out_links.clone();
                    finish_node(g, n, &links, &mut q)?;
                }
                for (d, f) in q {
                    deliver(g, outs, d, f)?;
                }
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Which frames of video source `s` the graph needs, decided before decoding: the first
/// filter's pushdown (select without scene, fps, trim) and an output's `-frames:v` limit
/// reached through one-to-one filters. None: every frame.
fn plan_keep(g: &mut Graph, files: &[InFile], outs: &mut [OutFile], s: usize, copyts: bool) -> Option<Vec<bool>> {
    let src = &g.sources[s];
    if src.dests.len() != 1 {
        return None;
    }
    let f = &files[src.file];
    let win = input::window(f, copyts);
    // Video straight into a null output (`-af loudnorm ... -f null -` on a movie): nothing
    // looks at the pictures, so none is decoded; the frame count and time come from the index.
    if let Dest::Out(o) = src.dests[0] {
        let of = &outs[g.outs[o].file];
        if of.fmt == Fmt::Null && !of.spec.shortest && of.spec.t.is_none() && of.spec.to.is_none() && of.spec.ss.is_none() {
            let (len, count, end) = input::null_video_stats(f, src.stream, win, of.spec.frames_v)?;
            let os = &mut g.outs[o];
            os.frames = count;
            os.last_t = end;
            // Each mapped stream contributes to the same output count.
            outs[os.file].v_frames += count;
            return Some(vec![false; len]);
        }
    }
    let idx = input::frame_index(f, src.stream, win)?;
    let mut keep: Option<Vec<bool>> = None;
    let mut d = src.dests[0];
    // The first filter that is not per-frame decides which frames it needs. The per-frame
    // filters before it (scale,drawtext before fps) then never see the frames it drops: each
    // frame they pass on is made from that frame alone, at its timestamp, so the result is the
    // same (`RETINA_PLAN_THROUGH=0`: only a first filter decides, for comparisons).
    let through = std::env::var("RETINA_PLAN_THROUGH").map_or(true, |v| v != "0");
    let src_tb = match &f.streams[src.stream].info {
        PadInfo::V(v) => v.tb,
        PadInfo::A(a) => a.tb,
    };
    let mut decider = d;
    for _ in 0..64 {
        let Dest::Node(n, 0) = decider else { break };
        let node = &g.nodes[n];
        let same_tb = matches!(node.outputs.first(), Some(PadInfo::V(v)) if v.tb == src_tb);
        if !through || node.in_media.len() != 1 || node.out_links.len() != 1 || node.hoisted || !same_tb || !node.filter.per_frame() {
            break;
        }
        match node.out_links[0] {
            Some(x) => decider = x,
            None => break,
        }
    }
    if let Dest::Node(n, 0) = decider {
        let node = &mut g.nodes[n];
        if node.in_media.len() == 1 && !node.hoisted {
            if let Some((k, bypass)) = node.filter.pushdown(&idx) {
                keep = Some(k);
                d = decider;
                if bypass && node.out_links.len() == 1 {
                    // The filter passes the frames through: look past it for a frame limit.
                    d = match node.out_links[0] {
                        Some(x) => x,
                        None => return keep,
                    };
                }
            }
        }
    }
    if let Some(k) = time_limit(g, files, outs, s, &idx) {
        keep = Some(match keep {
            Some(mut a) => {
                a.iter_mut().zip(&k).for_each(|(x, y)| *x &= *y);
                a
            }
            None => k,
        });
    }
    // Follow one-to-one filters (tile: N frames per sheet; synchronising filters with several
    // inputs that bound what they read) to an output with -frames:v N.
    let mut per = 1u64;
    let mut guard = 0;
    let mut retimed = false;
    let mut through: Vec<(usize, usize)> = vec![];
    loop {
        guard += 1;
        if guard > 64 {
            return keep;
        }
        match d {
            Dest::Out(o) => {
                // After retiming, the N-th output frame is not the N-th input frame.
                if g.outs[o].vsync.is_some() && retimed {
                    return keep;
                }
                // A constant frame rate drops and repeats frames: the same sync, run on the
                // index, tells how many are read. Half a tick early, as a first frame may be rounded up to
                // a tick, and two more when a filter picked or joined frames, for what it rounds.
                if let Some(v) = g.outs[o].vsync.as_ref().filter(|v| v.cfr) {
                    let Some(n) = outs[g.outs[o].file].spec.frames_v.filter(|_| through.is_empty()) else { return keep };
                    let exact = keep.is_none() && per == 1;
                    let mut k = keep.unwrap_or_else(|| vec![true; idx.len()]);
                    let at: Vec<usize> = (0..k.len()).filter(|&i| k[i]).collect();
                    let sheets: Vec<&[usize]> = at.chunks(per as usize).collect();
                    let mut vs = Vsync { tb: v.tb, cfr: true, offset: 0, offset_f: 0.5, next: 0, vscfr: false, written: 0, last: None, hist: [0; 3] };
                    let mut used = 0;
                    while used < sheets.len() && (vs.next as u64) < n {
                        // A sheet has the time and the duration of its first picture.
                        let first = used * per as usize;
                        let pts = idx[at[first]].0;
                        let dur = at.get(first + 1).map_or(0, |&i| idx[i].0 - pts);
                        vs.next += vs.plan(pts - idx[at[0]].0, dur, src_tb).1 as i64;
                        used += 1;
                    }
                    let used = if exact || n <= 1 { used } else { used + 2 };
                    sheets.iter().skip(used).flat_map(|s| s.iter()).for_each(|&i| k[i] = false);
                    return Some(k);
                }
                // A sheet (tile) before a synchronising filter: not planned.
                if per > 1 && !through.is_empty() {
                    return keep;
                }
                let mut lim = outs[g.outs[o].file].spec.frames_v.map(|n| n.saturating_mul(per));
                for &(n, pad) in through.iter().rev() {
                    lim = lim.and_then(|l| g.nodes[n].filter.input_frames_for(pad, l));
                }
                if let Some(n) = lim {
                    let mut k = keep.unwrap_or_else(|| vec![true; idx.len()]);
                    let mut c = 0u64;
                    for x in k.iter_mut() {
                        if *x {
                            if c >= n {
                                *x = false;
                            }
                            c += 1;
                        }
                    }
                    return Some(k);
                }
                return keep;
            }
            Dest::Node(n, pad) => {
                let node = &g.nodes[n];
                if node.in_media.len() > 1 && node.out_links.len() == 1 && node.filter.input_frames_for(pad, 1).is_some() && aligned(g, files, n, copyts) {
                    through.push((n, pad));
                    d = match node.out_links[0] {
                        Some(x) => x,
                        None => return keep,
                    };
                    continue;
                }
                if node.in_media.len() != 1 || node.out_links.len() != 1 {
                    return keep;
                }
                if !node.filter.one_to_one() {
                    // Only before any synchronising filter: `through` scales limits after it.
                    match node.filter.inputs_per_output() {
                        Some(k) if k > 0 && through.is_empty() => per = per.saturating_mul(k as u64),
                        _ => return keep,
                    }
                }
                retimed |= node.class == "setpts";
                d = match node.out_links[0] {
                    Some(x) => x,
                    None => return keep,
                };
            }
        }
    }
}

/// The frames a source needs when the output it feeds ends at a time (`-t`/`-to` on the
/// output) and every filter on the way keeps timestamps (scale, fps, crop, ...): the frames up to
/// that time plus one frame period of each fps on the way. None: no such limit. Without it
/// the parallel decoder would decode the whole input ahead of an output that stops early.
fn time_limit(g: &Graph, files: &[InFile], outs: &[OutFile], s: usize, idx: &[(i64, bool)]) -> Option<Vec<bool>> {
    // Not here: filters that hold frames and choose among them (palettegen, thumbnail): in
    // FFmpeg they also see the frames after the output's end.
    const KEEPS_TIME: &[&str] = &[
        "scale",
        "fps",
        "crop",
        "format",
        "hflip",
        "vflip",
        "transpose",
        "pad",
        "drawbox",
        "drawtext",
        "setsar",
        "setdar",
        "null",
        "copy",
        "trim",
        "select",
        "split",
        "setparams",
    ];
    let src = &g.sources[s];
    let PadInfo::V(sv) = &files[src.file].streams[src.stream].info else { return None };
    let mut margin = 0.0;
    // Every path from the source must reach outputs with an end time.
    let mut stack: Vec<Dest> = src.dests.clone();
    let mut end: f64 = f64::NEG_INFINITY;
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        seen += 1;
        if seen > 256 {
            return None;
        }
        match d {
            Dest::Out(o) => {
                let spec = &outs[g.outs[o].file].spec;
                let e = match (spec.t, spec.to, spec.ss) {
                    (Some(t), _, ss) => t + ss.unwrap_or(0.0),
                    (None, Some(to), _) => to,
                    _ => return None,
                };
                end = end.max(e);
            }
            Dest::Node(n, _) => {
                let node = &g.nodes[n];
                if !KEEPS_TIME.contains(&node.class.as_str()) {
                    return None;
                }
                if node.class == "fps" {
                    if let Some(PadInfo::V(v)) = node.outputs.first() {
                        margin += 1.0 / v.fps.f().max(1e-3);
                    }
                }
                for l in &node.out_links {
                    stack.push((*l)?);
                }
            }
        }
    }
    if !end.is_finite() {
        return None;
    }
    let lim = end + margin + 1.0 / sv.fps.f().max(1.0);
    Some(idx.iter().map(|&(p, _)| (p as f64 * sv.tb.f()) < lim).collect())
}

/// Whether every input of node `n` comes straight from a video source through filters that
/// keep frames and times (no setpts, trim, select...), the sources starting at the same time:
/// a synchroniser's N-th output then reads about N frames of each.
fn aligned(g: &Graph, files: &[InFile], n: usize, copyts: bool) -> bool {
    let mut first: Option<f64> = None;
    for pad in 0..g.nodes[n].in_media.len() {
        let mut d = Dest::Node(n, pad);
        let mut start = None;
        for _ in 0..64 {
            if let Some(s) = g.sources.iter().position(|s| s.dests.contains(&d)) {
                let src = &g.sources[s];
                let f = &files[src.file];
                let PadInfo::V(v) = &f.streams[src.stream].info else { return false };
                let Some(idx) = input::frame_index(f, src.stream, input::window(f, copyts)) else { return false };
                start = idx.first().map(|x| x.0 as f64 * v.tb.f());
                break;
            }
            let Some(m) = g.nodes.iter().position(|m| m.out_links.contains(&Some(d))) else { return false };
            let node = &g.nodes[m];
            let keeps = node.in_media.len() == 1 && (node.class == "split" || (node.filter.one_to_one() && node.class != "setpts"));
            if !keeps {
                return false;
            }
            d = Dest::Node(m, 0);
        }
        let Some(t) = start else { return false };
        if first.is_some_and(|f0| (f0 - t).abs() > 1e-3) {
            return false;
        }
        first = Some(t);
    }
    true
}

fn use_mp4_stats(of: &OutFile) -> bool {
    of.fmt == Fmt::Mp4 && (of.copy_video.is_some() || of.copy_audio.is_some() || of.spec.shortest)
}

/// Read a finished index only on request. The input durations and packet
/// counts can include cut material and hidden reference frames.
fn mp4_stats(of: &mut OutFile) -> Result<f64> {
    use crate::media::mp4::{presentation, segments, Mp4};
    let m = Mp4::open(&of.path)?;
    of.bytes = m.size;
    of.v_frames = m.video().map_or(0, |t| presentation(t, m.movie_timescale).into_iter().flatten().count() as u64);
    of.a_samples = m.audio().map_or(0, |t| {
        let seconds: f64 = segments(t, m.movie_timescale).iter().filter(|s| s.media.is_some()).map(|s| s.dur).sum();
        let rate = t.entries.first().map_or(t.timescale, |e| e.sample_rate);
        (seconds * rate as f64).round() as u64
    });
    Ok(m.duration_s())
}

/// Copy the streams of one output into the MP4 `out`.
fn copy_streams(files: &[InFile], feeds: &[(Media, Feed)], o: &args::Output, out: &std::path::Path) -> Result<()> {
    let no = |why: &str| Err(args::unsupported(format!("stream copy: {why}; re-encode instead (-c:v libx264 -c:a aac)")));
    if o.vf.is_some() || o.af.is_some() || o.size.is_some() {
        bail!("Filtergraph was specified for a stream that is copied (-c copy): filtering and streamcopy cannot be used together");
    }
    if o.frames_v.is_some() || o.frames_a.is_some() || o.fs.is_some() {
        return no("-frames and -fs are not supported with it (cut with -t)");
    }
    let mut from = vec![];
    for (m, f) in feeds {
        match f {
            Feed::Stream(f, _) => from.push((*m, *f)),
            Feed::Pad(..) => return no("a filter's output has no packets to copy"),
        }
    }
    let of = |m: Media| from.iter().find(|x| x.0 == m).map(|x| x.1);
    let (video, audio) = (of(Media::Video), of(Media::Audio));
    if let (Some(v), Some(a)) = (video, audio) {
        if o.shortest {
            return no("-shortest with two streams is not supported");
        }
        // Two inputs, the picture of one and the sound of the other (a mux, as render engines
        // join a silent video and its soundtrack).
        if v != a {
            return copy_mux(&files[v], &files[a], o, out);
        }
    }
    let f = &files[from[0].1];
    let (src, out) = (std::path::PathBuf::from(&f.spec.path), out.to_path_buf());
    let window = copy_window(f, o);
    let trim = |input: std::path::PathBuf, out: std::path::PathBuf, start: f64, end: Option<f64>| -> Result<()> {
        crate::edit::trim(&crate::edit::TrimOpts {
            input,
            out,
            start,
            end,
            start_frame: None,
            end_frame: None,
            snap: false,
            // -c copy: the audio packets are copied too, as FFmpeg does.
            audio: crate::edit::AudioMode::Copy,
            edit_list_only: true,
        })?;
        Ok(())
    };
    let clips = match &f.kind {
        input::Kind::Concat { files } => files.clone(),
        input::Kind::Container { .. } => vec![src.clone()],
        input::Kind::Loop { file, times } if matches!(**file, input::Kind::Container { .. }) => {
            vec![src.clone(); times.filter(|n| *n < 100_000).map_or(0, |n| n as usize + 1)]
        }
        _ => return no(&format!("{} holds no packets that an MP4 takes as they are", f.spec.path)),
    };
    if clips.is_empty() {
        return no("an endless -stream_loop is not supported with it");
    }
    if video.is_none() {
        // The audio track's packets as they are (an .m4a remux); a cut is not a copy here.
        if window.is_some() || clips.len() > 1 || matches!(f.kind, input::Kind::Concat { .. }) {
            return no("cutting or joining the sound alone is not supported");
        }
        return remux(&src, &out, false, true, o);
    }
    // Without its sound first, then cut or joined.
    let silent = |input: &std::path::Path, out: &std::path::Path| -> Result<()> { remux(input, out, true, false, o) };
    if clips.len() > 1 || matches!(f.kind, input::Kind::Concat { .. }) {
        if window.is_some() {
            return no("cutting while joining clips is not supported: join first, then cut");
        }
        let joined = if audio.is_some() { out.clone() } else { out.with_extension("retina-tmp.mp4") };
        let r = match &clips[..] {
            [one] => trim(one.clone(), joined.clone(), 0.0, None),
            _ => crate::edit::concat(&crate::edit::ConcatOpts { inputs: clips, audio: crate::edit::AudioMode::Copy, out: joined.clone() }).map(|_| ()),
        };
        if audio.is_some() {
            return r;
        }
        let r = r.and_then(|_| silent(&joined, &out));
        let _ = std::fs::remove_file(&joined);
        return r;
    }
    let Some((start, len)) = window else {
        // A remux: every packet of the video and audio tracks, edit lists kept.
        return remux(&src, &out, true, audio.is_some(), o);
    };
    // A stream-copy cut is exact to the frame (FFmpeg's keeps part of the GOP before -ss
    // visible, a number of frames that depends on the encoder); H.264 hidden references are
    // re-encoded only where the cut falls inside a GOP.
    let end = len.map(|l| start + l);
    if audio.is_some() {
        return trim(src, out, start, end);
    }
    let tmp = out.with_extension("retina-tmp.mp4");
    let r = silent(&src, &tmp).and_then(|_| trim(tmp.clone(), out, start, end));
    let _ = std::fs::remove_file(&tmp);
    r
}

/// `-i video -i audio -c:v copy -c:a copy out.mp4`: the picture of one input and the sound of
/// another, packets copied. No cut; the audio is kept whole, as FFmpeg does.
fn copy_mux(vi: &InFile, ai: &InFile, o: &args::Output, out: &std::path::Path) -> Result<()> {
    let refuse = |why: &str| -> Result<()> { Err(args::unsupported(format!("stream copy of two inputs: {why}; re-encode instead (-c:a aac)"))) };
    let plain = |f: &InFile| matches!(f.kind, input::Kind::Container { .. });
    if copy_window(vi, o).is_some() || copy_window(ai, o).is_some() {
        return refuse("only whole tracks (no -ss, -t or -to) are copied");
    }
    if !plain(vi) || !plain(ai) {
        return refuse("one of them holds no packets that an MP4 takes as they are");
    }
    let (vi, ai) = (&vi.spec, &ai.spec);
    let tmp = out.with_extension("retina-mux.mp4");
    let r = crate::edit::mux_cmd(&crate::edit::MuxOpts {
        video: vi.path.clone().into(),
        audio: Some(ai.path.clone().into()),
        strip_audio: false,
        out: tmp.clone(),
        bitrate: 128_000,
        audio_mode: crate::edit::AudioMode::Auto,
        whole_audio: true,
        metadata: o.metadata.clone(),
        mdta: o.movflags.as_deref().is_some_and(|m| m.contains("use_metadata_tags")),
    });
    let r = r.and_then(|v| {
        // FFmpeg copies every audio packet, also past the video's end; so does this mux.
        if v.get("audio_mode").and_then(|m| m.as_str()) != Some("copied") {
            Err(anyhow::Error::new(Unsupported(
                "stream copy of two inputs: this audio track cannot be copied packet for packet; re-encode it (-c:a aac)".into(),
            )))
        } else {
            Ok(())
        }
    });
    match r {
        Ok(()) => {
            std::fs::rename(&tmp, out)?;
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Copy the first video and (when asked) audio track of an MP4/MOV/WebM/MKV into an MP4,
/// packet for packet, with their edit lists.
fn remux(src: &std::path::Path, out: &std::path::Path, video: bool, audio: bool, o: &args::Output) -> Result<()> {
    use crate::media::mp4::{Kind as TK, Mp4};
    let m = Mp4::open(src)?;
    let mut tracks = vec![];
    for (kind, take) in [(TK::Video, video), (TK::Audio, audio)] {
        tracks.extend(take.then_some(kind).and_then(|k| crate::edit::whole_track(&m, k)));
    }
    if tracks.is_empty() {
        bail!("{}: no video or audio track to copy", src.display());
    }
    // -metadata, as mdta keys with -movflags use_metadata_tags (FFmpeg's remux keeps them).
    let mdta = o.movflags.as_deref().is_some_and(|m| m.contains("use_metadata_tags"));
    crate::media::mux::write_with_meta(out, &tracks, &[&m], &o.metadata, mdta)?;
    Ok(())
}

/// Stands in for a filter moved to the decoder threads.
struct Hoisted;
impl Filter for Hoisted {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, i: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(i.to_vec())
    }
    fn push(&mut self, _: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        ctx.emit(0, f);
        Ok(())
    }
}

/// The decoder-side map of a blind source ([`Source::blind`]): the picture keeps its size and
/// loses its samples (nothing after it reads them).
struct DropPixels;
impl Filter for DropPixels {
    fn inputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn outputs(&self) -> Vec<Media> {
        vec![Media::Video]
    }
    fn configure(&mut self, i: &[PadInfo]) -> Result<Vec<PadInfo>> {
        Ok(i.to_vec())
    }
    fn push(&mut self, _: usize, f: Frame, ctx: &mut Ctx) -> Result<()> {
        ctx.emit(0, f);
        Ok(())
    }
    fn as_map(&self) -> Option<&dyn MapFilter> {
        Some(self)
    }
}
impl MapFilter for DropPixels {
    fn reads(&self) -> (bool, bool) {
        (false, false)
    }
    fn map(&self, mut f: VFrame) -> Result<VFrame> {
        let (w, h) = (f.img.w(), f.img.h());
        f.img = Img::Yuv(crate::media::frame::Yuv { w, h, y: vec![], u: vec![], v: vec![] });
        Ok(f)
    }
    fn map_planes(&self, p: &crate::media::frame::Planes) -> Option<Result<Img>> {
        Some(Ok(Img::Yuv(crate::media::frame::Yuv { w: p.w, h: p.h, y: vec![], u: vec![], v: vec![] })))
    }
}

/// Entry point for `retina <ffmpeg arguments>`. Returns the exit code.
pub fn main(argv: &[String]) -> i32 {
    if argv.iter().any(|a| a == "-filters") {
        print!("{}", registry::listing());
        return 0;
    }
    // -h filter=NAME.
    if let Some(name) = argv.iter().skip_while(|a| !matches!(a.as_str(), "-h" | "-help" | "--help" | "-?")).nth(1).and_then(|a| a.strip_prefix("filter=")) {
        return match registry::help(name) {
            Some(text) => {
                print!("{text}");
                0
            }
            None => fail(args::unsupported(format!("No such filter: '{name}'. Retina implements: {}", registry::names().join(", "))), 32),
        };
    }
    // -version, -encoders, -demuxers, -muxers, -formats: listings in FFmpeg's shape.
    if let Some(text) = super::caps::listing("ffmpeg", argv) {
        print!("{text}");
        return 0;
    }
    let job = match args::parse(argv) {
        Ok(j) => j,
        Err(e) => return fail(e, 32),
    };
    let level = job.global.level;
    stage::clean_on_signals();
    match run(job) {
        Ok(()) => 0,
        Err(e) => fail(e, level),
    }
}

/// An input that could not be opened, named unless the message does it.
fn opening(e: anyhow::Error, path: &str) -> anyhow::Error {
    if e.downcast_ref::<Unsupported>().is_some() || e.chain().any(|c| c.downcast_ref::<crate::media::mp4::Unsupported>().is_some_and(|u| u.known())) {
        e
    } else {
        anyhow!("Error opening input file {path}: {e}")
    }
}

pub fn fail(e: anyhow::Error, level: i32) -> i32 {
    // An option or a filter, or a file whose format or codec Retina does not read.
    let file = |c: &&(dyn std::error::Error + 'static)| c.downcast_ref::<crate::media::mp4::Unsupported>().is_some_and(|u| u.known());
    let unsup = e.downcast_ref::<Unsupported>().is_some() || e.chain().any(|c| file(&c));
    if level >= ERROR || unsup {
        if unsup {
            let text = format!("{e:#}");
            eprintln!("retina: unsupported: {}", text.strip_prefix("unsupported ").unwrap_or(&text));
        } else {
            eprintln!("{e:#}");
        }
    }
    if unsup {
        69
    } else {
        1
    }
}

#[cfg(test)]
mod vsync_tests {
    use super::*;

    fn plan_all(cfr: bool, rate: i64, pts_ms: &[i64], dur_ms: i64) -> Vec<(usize, i64)> {
        let mut v = Vsync { tb: Q::new(1, rate), cfr, offset: 0, offset_f: 0.0, next: 0, vscfr: false, written: 0, last: None, hist: [0; 3] };
        let mut out = vec![];
        for (k, &p) in pts_ms.iter().enumerate() {
            let (_, nb) = v.plan(p, dur_ms, Q::new(1, 1000));
            for _ in 0..nb {
                out.push((k, v.next));
                v.next += 1;
                v.written += 1;
            }
        }
        out
    }

    #[test]
    fn vfr_drops_frames_that_share_a_tick() {
        // 50 fps frames sped up 2x (10 ms apart) on a 50 fps encoder: after the first ticks
        // every other frame stays (FFmpeg keeps 152 of 300 frames this way).
        let pts: Vec<i64> = (0..8).map(|k| k * 10).collect();
        let out = plan_all(false, 50, &pts, 20);
        assert_eq!(out.iter().map(|o| o.0).collect::<Vec<_>>(), vec![0, 1, 2, 3, 5, 7]);
    }

    #[test]
    fn cfr_picks_frames_like_ffmpeg_r10() {
        // 23.976 fps frames (41 ms) at -r 10: FFmpeg shows frames 0, 1, 2, 4, 6, 9.
        let pts: Vec<i64> = (0..12).map(|k| (k as f64 * 1001.0 / 24.0).round() as i64).collect();
        let out = plan_all(true, 10, &pts, 41);
        assert_eq!(out.iter().map(|o| o.0).take(6).collect::<Vec<_>>(), vec![0, 1, 2, 4, 6, 9]);
    }

    #[test]
    fn vfr_keeps_slowed_frames_on_their_ticks() {
        let pts: Vec<i64> = (0..4).map(|k| k * 80).collect();
        let out = plan_all(false, 25, &pts, 40);
        assert_eq!(out, vec![(0, 0), (1, 2), (2, 4), (3, 6)]);
    }
}
