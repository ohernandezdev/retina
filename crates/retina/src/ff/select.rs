//! Stream specifiers, and which streams an output gets.
//!
//! One matcher reads FFmpeg's stream specifiers everywhere: in `-map`, in filtergraph labels
//! and behind the options (`-c:a:0`, `-metadata:s:1`), where it is resolved against the output's
//! own streams in their mapped order. The selection works on every stream of the inputs
//! ([`crate::media::streams`]): a stream FFmpeg would take and Retina cannot carry stops the job
//! with exit 69 and is named.

use super::args::{unsupported, Output};
use super::filter::Media;
use super::input::InFile;
use super::output::Fmt;
use crate::media::streams::Stream;
use anyhow::{anyhow, bail, Result};

/// Whether `spec` names stream `i` of `all`. Forms: nothing, `N`, `TYPE`, `TYPE:SPEC` (`v`, `V`,
/// `a`, `s`, `d`, `t`), `m:KEY[:VALUE]` for the language and the title, `i:ID`/`#ID`, `u`. `tags`:
/// whether the streams' tags and ids are known (an input's; an output's are not yet). FFmpeg's
/// other forms (programs, groups, dispositions) are refused.
pub fn names(spec: &str, all: &[Stream], i: usize, tags: bool) -> Result<bool> {
    let mut left: Vec<usize> = (0..all.len()).collect();
    let mut rest = spec;
    let bad = || anyhow!("Invalid stream specifier: {spec}.");
    let no = |what: &str| unsupported(format!("stream specifier '{spec}': {what} (use an index or a type: 1, v, a:0)"));
    while !rest.is_empty() {
        let (head, tail) = rest.split_once(':').unwrap_or((rest, ""));
        rest = tail;
        if let Ok(n) = head.parse::<usize>() {
            if !rest.is_empty() {
                return Err(bad());
            }
            return Ok(left.get(n) == Some(&i));
        }
        match head {
            "v" | "a" | "s" | "d" | "t" => left.retain(|&k| all[k].kind == head.chars().next().unwrap()),
            "V" => left.retain(|&k| all[k].kind == 'v' && !all[k].cover),
            "u" => left.retain(|&k| !matches!(all[k].kind, 'd' | 't')),
            "m" if tags => {
                let (key, value) = rest.split_once(':').map_or((rest, None), |(k, v)| (k, Some(v)));
                let of = |s: &Stream| match key {
                    "language" => s.language.clone(),
                    "title" => s.title.clone(),
                    _ => None,
                };
                if !matches!(key, "language" | "title") {
                    return Err(no("only the language and the title are matched"));
                }
                left.retain(|&k| of(&all[k]).is_some_and(|t| value.is_none_or(|v| t == v)));
                rest = "";
            }
            "i" if tags => {
                let n = rest.strip_prefix("0x").map_or_else(|| rest.parse().ok(), |h| u64::from_str_radix(h, 16).ok()).ok_or_else(bad)?;
                left.retain(|&k| all[k].id == n);
                rest = "";
            }
            h if h.starts_with('#') && tags => {
                let h = &h[1..];
                let n = h.strip_prefix("0x").map_or_else(|| h.parse().ok(), |h| u64::from_str_radix(h, 16).ok()).ok_or_else(bad)?;
                left.retain(|&k| all[k].id == n);
            }
            "m" | "i" => return Err(no("the tags and ids of an output's streams are not matched")),
            "p" => return Err(no("programs are not read")),
            "g" => return Err(no("stream groups are not read")),
            "disp" => return Err(no("dispositions are not matched")),
            _ => return Err(bad()),
        }
    }
    Ok(left.contains(&i))
}

/// The rows of one input that a map's specifier names. `-map 0:v?`: the `?` is removed first.
fn rows(files: &[InFile], map: &str) -> Result<(usize, Vec<usize>)> {
    let (f, spec) = map.split_once(':').unwrap_or((map, ""));
    let n: usize = f.parse().map_err(|_| anyhow!("Invalid stream specifier: {map}"))?;
    let Some(file) = files.get(n) else { bail!("Invalid input file index: {f}.") };
    let mut v = vec![];
    for i in 0..file.rows.len() {
        if !file.rows[i].skip && names(spec, &file.rows, i, true)? {
            v.push(i);
        }
    }
    Ok((n, v))
}

/// The decodable stream behind a row, or why there is none.
fn readable(files: &[InFile], f: usize, row: usize) -> Result<usize> {
    if let Some(s) = files[f].streams.iter().position(|s| s.index == row) {
        return Ok(s);
    }
    let r = &files[f].rows[row];
    let why = match (r.kind, r.cover) {
        ('v', true) => "cover pictures are not read; leave it out with -vn (or -map 0:V -map 0:a)",
        ('v', _) => "only the first video track of a file is read; choose it with -map 0:v:0",
        ('a', _) => "only the first audio track of a file is read; choose it with -map 0:a:0",
        ('s', _) => "subtitle tracks are not written; leave them out with -sn (or -map 0:v -map 0:a)",
        ('t', _) => "attachments are not written; leave them out with -map 0:v -map 0:a",
        _ => "data tracks are not written; leave them out with -map 0:v -map 0:a",
    };
    Err(unsupported(format!("stream #{f}:{row}, {}: {why}", r.describe())))
}

/// One stream of one input, for a filtergraph label such as `0:v` or `1:a:0`.
pub fn label(files: &[InFile], l: &str, media: Media) -> Result<(usize, usize)> {
    let kind = if media == Media::Video { 'v' } else { 'a' };
    let (f, v) = rows(files, l)?;
    let row = v.into_iter().find(|&r| files[f].rows[r].kind == kind).ok_or_else(|| anyhow!("Stream specifier '{l}' matches no streams."))?;
    Ok((f, readable(files, f, row)?))
}

/// FFmpeg's automatic choice of a stream of a kind (measured): in each file the streams marked
/// as default go first, then the largest picture or the most channels, then the first; between
/// files the mark does not count. A cover is taken when there is no other picture.
fn best(files: &[InFile], kind: char) -> Option<(usize, usize)> {
    let score = |s: &Stream| match kind {
        'v' if s.cover => 0,
        'v' => (s.width * s.height).max(1),
        'a' => s.channels.max(1),
        // Text subtitles: the ones the encoders of these containers take.
        _ => 1,
    };
    let text = |s: &Stream| kind != 's' || matches!(s.codec.as_str(), "subrip" | "ass" | "webvtt" | "mov_text" | "ttml");
    let mut best: Option<((usize, usize), u64)> = None;
    for (f, file) in files.iter().enumerate() {
        let all = file.rows.iter().enumerate().filter(|(_, s)| s.kind == kind && !s.skip && text(s));
        let in_file = all.map(|(i, s)| (i, (s.default && !s.cover, score(s)))).reduce(|a, b| if b.1 > a.1 { b } else { a });
        if let Some((i, (_, n))) = in_file {
            if best.is_none_or(|b| n > b.1) {
                best = Some(((f, i), n));
            }
        }
    }
    best.map(|b| b.0)
}

/// The kinds FFmpeg's muxer of this format takes without `-map`.
fn automatic(fmt: Fmt, o: &Output) -> &'static [char] {
    let ext = o.path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match fmt {
        Fmt::Wav | Fmt::Adts => &['a'],
        Fmt::Flac => &['c', 'a'],
        // FFmpeg's .ogg holds a Theora picture; .opus and .oga hold sound only.
        Fmt::Ogg if o.format.as_deref().map_or(ext == "ogg", |f| f == "ogg") => &['v', 'a'],
        Fmt::Ogg => &['a'],
        Fmt::Gif | Fmt::Webp | Fmt::Image2 => &['v'],
        Fmt::Raw if o.format.as_deref().is_some_and(|f| super::audio_out::raw_pcm(f).is_some()) => &['a'],
        Fmt::Raw => &['v'],
        Fmt::Webm | Fmt::Mkv => &['v', 'a', 's'],
        _ => &['v', 'a'],
    }
}

/// What an output stream is made of: a stream of an input, or an output pad of the complex
/// graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feed {
    Stream(usize, usize),
    Pad(usize, usize),
}

/// The streams of an output, in order. `label`: the complex graph's output with a name (taken
/// once); `loose`: its outputs without one, which go to the first output.
pub fn streams(
    files: &[InFile],
    o: &Output,
    fmt: Fmt,
    mut label: impl FnMut(&str) -> Result<(Media, Feed)>,
    loose: Vec<(Media, Feed)>,
) -> Result<Vec<(Media, Feed)>> {
    enum Want {
        Row(usize, usize),
        Pad(Media, Feed),
    }
    let mut want: Vec<Want> = vec![];
    let kind = |w: &Want| match w {
        Want::Row(f, r) => files[*f].rows[*r].kind,
        Want::Pad(Media::Video, _) => 'v',
        Want::Pad(..) => 'a',
    };
    let off = |k: char| match k {
        'v' => o.vn,
        'a' => o.an,
        's' => o.sn,
        'd' => o.dn,
        _ => false,
    };
    // An output of the complex graph without a name goes to the first file, mapped or not.
    want.extend(loose.into_iter().map(|(m, f)| Want::Pad(m, f)));
    for m in &o.maps {
        if let Some(l) = m.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
            let (media, feed) = label(l)?;
            want.push(Want::Pad(media, feed));
        } else if let Some(m) = m.strip_prefix('-') {
            let (f, v) = rows(files, m.trim_end_matches('?'))?;
            want.retain(|w| !matches!(w, Want::Row(ff, r) if *ff == f && v.contains(r)));
        } else {
            let (f, v) = rows(files, m.trim_end_matches('?'))?;
            if v.is_empty() && !m.ends_with('?') {
                bail!("Stream map '{m}' matches no streams.");
            }
            want.extend(v.into_iter().map(|r| Want::Row(f, r)));
        }
    }
    if o.maps.is_empty() {
        for &k in automatic(fmt, o) {
            let k2 = if k == 'c' { 'v' } else { k };
            if want.iter().any(|w| kind(w) == k2) || off(k2) {
                continue;
            }
            // 'c': a FLAC file holds a cover, not a film.
            if let Some((f, r)) = best(files, k2).filter(|&(f, r)| k != 'c' || files[f].rows[r].cover) {
                want.push(Want::Row(f, r));
            }
        }
        // Nothing is written for a null output: a stream that is not read is not lost.
        if fmt == Fmt::Null {
            want.retain(|w| !matches!(w, Want::Row(f, r) if readable(files, *f, *r).is_err()));
        }
        // In FFmpeg's order, whatever the order of the table above.
        if want.iter().all(|w| matches!(w, Want::Row(..))) {
            want.sort_by_key(|w| "vas".find(kind(w)));
        }
    }
    want.retain(|w| !off(kind(w)));
    let mut v = vec![];
    for w in want {
        v.push(match w {
            Want::Pad(m, f) => (m, f),
            Want::Row(f, r) => {
                let s = readable(files, f, r)?;
                (files[f].streams[s].media, Feed::Stream(f, s))
            }
        });
    }
    if v.is_empty() {
        bail!("Output file '{}' does not contain any stream", o.path);
    }
    if fmt == Fmt::Null {
        return Ok(v);
    }
    let sound = v.iter().any(|x| x.0 == Media::Audio);
    if matches!(fmt, Fmt::Nut | Fmt::FrameMd5) && sound || fmt == Fmt::Md5 && v.len() > 1 {
        let what = match fmt {
            Fmt::Nut => "a nut file holds one raw video stream here; leave the sound out with -an",
            Fmt::FrameMd5 => "framemd5 is written for the pictures only; leave the sound out with -an (for the sound: -vn -f md5)",
            _ => "md5 is written for one stream; choose it with -an or -vn",
        };
        return Err(unsupported(format!("{}: {what}", o.path)));
    }
    // What the writers hold: one picture and one sound, each where the format has it.
    let takes = |k: char| automatic(fmt, o).contains(&k) && !(fmt == Fmt::Ogg && k == 'v');
    for (media, name, k) in [(Media::Video, "video", 'v'), (Media::Audio, "audio", 'a')] {
        match v.iter().filter(|x| x.0 == media).count() {
            0 => {}
            _ if !takes(k) => {
                let no = if k == 'v' { "-vn" } else { "-an" };
                return Err(unsupported(format!("{}: {} files hold no {name} here; leave it out with {no}", o.path, fmt.name())));
            }
            1 => {}
            n => return Err(unsupported(format!("{}: {n} {name} streams were selected and Retina writes one in each file", o.path))),
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(kinds: &str) -> Vec<Stream> {
        kinds.chars().enumerate().map(|(i, kind)| Stream { kind, id: i as u64 + 1, ..Default::default() }).collect()
    }

    #[test]
    fn specifiers() {
        let mut all = of("avaas");
        all[3].language = Some("spa".into());
        all[4].language = Some("spa".into());
        let hits = |spec: &str| -> Vec<usize> { (0..all.len()).filter(|&i| names(spec, &all, i, true).unwrap()).collect() };
        assert_eq!(hits(""), [0, 1, 2, 3, 4]);
        assert_eq!(hits("0"), [0]);
        assert_eq!(hits("9"), [] as [usize; 0]);
        assert_eq!(hits("v"), [1]);
        assert_eq!(hits("v:0"), [1]);
        assert_eq!(hits("v:1"), [] as [usize; 0]);
        assert_eq!(hits("a"), [0, 2, 3]);
        assert_eq!(hits("a:1"), [2]);
        assert_eq!(hits("s:0"), [4]);
        assert_eq!(hits("m:language:spa"), [3, 4]);
        assert_eq!(hits("a:m:language:spa"), [3]);
        assert_eq!(hits("i:2"), [1]);
        assert_eq!(hits("#0x3"), [2]);
        for bad in ["x", "v:z", "0:1", "a:-1", "a:0:1"] {
            let e = names(bad, &all, 0, true).unwrap_err();
            assert!(e.to_string().starts_with("Invalid stream specifier"), "{bad}: {e}");
        }
        for no in ["p:1", "g:0", "disp:default", "m:artist:x"] {
            assert!(names(no, &all, 0, true).unwrap_err().downcast_ref::<super::super::args::Unsupported>().is_some(), "{no}");
        }
        assert!(names("m:language:spa", &all, 0, false).is_err());
    }
}
