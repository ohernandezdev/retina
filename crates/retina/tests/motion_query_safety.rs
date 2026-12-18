//! Retina Motion RM-05: regression tests for the review of 0e65233 (R1 to R6). What an index
//! writer may replace, sources bound to the run that reads them, bounded work under small byte
//! limits, exact candidate counts, picture sizes checked against the decoder, and coverage of
//! windows the tracker never analysed. Then the re-review of 8530e55: large outputs hold at most
//! the cache of encoded images and one image (N1), the held manifest and trace are read from
//! their start whatever the offset their duplicated handles share (N2), and nothing is written
//! anywhere inside a published evidence directory. Every fixture is generated here; the expected
//! values are written from the fixtures' construction, not from a run.
mod common;
use common::*;
use retina::motion::index::{self, BuildOpts, Stage};
use retina::motion::query;
use serde_json::{json, Value};
use sha2::Digest;
use std::path::{Path, PathBuf};

fn sha(p: &Path) -> String {
    sha2::Sha256::digest(std::fs::read(p).unwrap()).iter().map(|b| format!("{b:02x}")).collect()
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

/// A 160x120 clip of `n` frames at 30 fps: a flat background of luma `bg` with a bright square
/// moving 3 px a frame. Two clips with the same `n` have the same timestamps.
fn clip(path: &Path, n: u32, bg: u8) {
    encode_av(
        path,
        160,
        120,
        30,
        n,
        |f, img| {
            fill(img, 0, 0, 160, 120, [bg, bg, bg]);
            let fg = 255 - bg;
            fill(img, (f as usize * 3) % 140, 50, 16, 16, [fg, fg, fg]);
        },
        None,
    );
}

/// Every file in `d` (names only), sorted.
fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn index_ok(input: &Path, extra: &[&str]) -> Value {
    let mut a = vec!["motion", "index", s(input), "--json"];
    a.extend_from_slice(extra);
    let (code, r) = json_run(&a);
    assert_eq!(code, 0, "{r}");
    r
}

/// R1, the five review cases: an existing file that is not a Retina index is never replaced,
/// with `--index`, by default, with `--force` and with `query --reindex`; the run is refused
/// (exit 2) before any lock or temporary file is created.
#[test]
fn unrelated_files_are_never_replaced() {
    let d = tmp("motion_query_safety", "r1");
    clip(&d.join("clip.mp4"), 30, 40);
    std::fs::write(d.join("notes.txt"), b"precious notes\n").unwrap();
    std::fs::write(d.join("req.json"), br#"{"session":"clip.mp4","window_s":[0.2,0.4]}"#).unwrap();
    std::fs::create_dir(d.join("other")).unwrap();
    std::fs::write(d.join("other/session.json"), br#"{"schema":"motion/0.1"}"#).unwrap();
    std::fs::copy(d.join("clip.mp4"), d.join("clip2.mp4")).unwrap();
    std::fs::write(d.join("clip2.mp4.retina-motion-index"), b"user data\n").unwrap();
    // A published evidence directory, from a fresh index elsewhere.
    let ok = tmp("motion_query_safety", "r1-ok");
    clip(&ok.join("clip.mp4"), 30, 40);
    index_ok(&ok.join("clip.mp4"), &[]);
    let (code, r) = json_run(&["motion", "query", s(&ok.join("clip.mp4")), "--window", "0.1..0.3", "--out", s(&d.join("ev1")), "--json"]);
    assert_eq!(code, 0, "{r}");
    let watched = ["notes.txt", "req.json", "other/session.json", "clip2.mp4.retina-motion-index", "ev1/evidence.json", "clip.mp4", "clip2.mp4"];
    let before: Vec<String> = watched.iter().map(|f| sha(&d.join(f))).collect();
    let listing = (names(&d), names(&d.join("other")), names(&d.join("ev1")));
    let cases: Vec<Vec<String>> = vec![
        vec!["motion", "index", s(&d.join("clip.mp4")), "--index", s(&d.join("notes.txt")), "--json"],
        vec!["motion", "query", "--request", s(&d.join("req.json")), "--index", s(&d.join("req.json")), "--reindex", "--out", s(&d.join("o2")), "--json"],
        vec!["motion", "index", s(&d.join("clip.mp4")), "--index", s(&d.join("other/session.json")), "--force", "--json"],
        vec!["motion", "index", s(&d.join("clip2.mp4")), "--json"],
        vec![
            "motion",
            "query",
            s(&d.join("clip.mp4")),
            "--index",
            s(&d.join("ev1/evidence.json")),
            "--reindex",
            "--window",
            "0.1..0.2",
            "--out",
            s(&d.join("o5")),
            "--json",
        ],
        // An empty file, a lock holding data, an index inside --out.
        vec!["motion", "index", s(&d.join("clip.mp4")), "--index", s(&d.join("ev1/images")), "--json"],
    ]
    .into_iter()
    .map(|v| v.into_iter().map(String::from).collect())
    .collect();
    for (k, c) in cases.iter().enumerate() {
        let a: Vec<&str> = c.iter().map(|x| x.as_str()).collect();
        let (code, r) = json_run(&a);
        assert_eq!(code, 2, "case {k}: {r}");
        assert_eq!(r["usage"], json!(true), "case {k}");
    }
    let after: Vec<String> = watched.iter().map(|f| sha(&d.join(f))).collect();
    assert_eq!(before, after, "no watched file changed");
    assert_eq!((names(&d), names(&d.join("other")), names(&d.join("ev1"))), listing, "no lock, temporary file or output was created");
    // An empty file is not an index either; a lock file that holds data is not a lock.
    std::fs::write(d.join("empty.idx"), b"").unwrap();
    let (code, _) = json_run(&["motion", "index", s(&d.join("clip.mp4")), "--index", s(&d.join("empty.idx")), "--json"]);
    assert_eq!(code, 2);
    std::fs::write(d.join("x.idx.lock"), b"not a lock").unwrap();
    let (code, _) = json_run(&["motion", "index", s(&d.join("clip.mp4")), "--index", s(&d.join("x.idx")), "--json"]);
    assert_eq!(code, 2);
    assert_eq!(std::fs::read(d.join("x.idx.lock")).unwrap(), b"not a lock");
    assert!(!d.join("x.idx").exists() && !d.join("empty.idx.lock").exists());
    let (code, _) = json_run(&["motion", "query", s(&d.join("clip.mp4")), "--index", s(&d.join("o6/i.idx")), "--reindex", "--out", s(&d.join("o6")), "--json"]);
    assert_eq!(code, 2, "an index inside --out");
    assert!(!d.join("o6").exists());
}

/// R1: a damaged or stale Retina index is still rebuilt (by `motion index` and by `query
/// --reindex`), and a read-only query still reports it with exit status 4.
#[test]
fn damaged_and_stale_indexes_are_still_rebuilt() {
    let d = tmp("motion_query_safety", "rebuild");
    let v = d.join("clip.mp4");
    clip(&v, 30, 40);
    index_ok(&v, &[]);
    let ip = d.join("clip.mp4.retina-motion-index");
    let good = std::fs::read(&ip).unwrap();
    let nl = good.iter().position(|&b| b == b'\n').unwrap();
    for (what, bytes, status) in [
        ("truncated body", good[..good.len() - 40].to_vec(), "partial"),
        (
            "bit flip",
            {
                let mut b = good.clone();
                b[nl + 30] ^= 1;
                b
            },
            "corrupt",
        ),
    ] {
        std::fs::write(&ip, &bytes).unwrap();
        let (code, r) = json_run(&["motion", "query", s(&v), "--frames", "0..4", "--out", s(&d.join(format!("ro-{status}-{}", bytes.len()))), "--json"]);
        assert_eq!((code, r["index"]["status"].as_str().unwrap()), (4, status), "{what}: {r}");
        let r = index_ok(&v, &[]);
        assert_eq!((r["index"]["status"].as_str(), r["index"]["replaced"].as_bool()), (Some("built"), Some(true)), "{what}");
        std::fs::write(&ip, &bytes).unwrap();
        let out = d.join(format!("re-{}", bytes.len()));
        let (code, r) = json_run(&["motion", "query", s(&v), "--frames", "0..4", "--reindex", "--out", s(&out), "--json"]);
        assert_eq!((code, r["index"]["status"].as_str()), (0, Some("rebuilt")), "{what}: {r}");
    }
    // A header cut before the format name is not recognisable as an index: a read-only query
    // reports it (exit 4, partial), a writer refuses it (exit 2) and leaves it as it is.
    std::fs::write(&ip, &good[..20]).unwrap();
    let (code, r) = json_run(&["motion", "query", s(&v), "--frames", "0..4", "--out", s(&d.join("ro-header")), "--json"]);
    assert_eq!((code, r["index"]["status"].as_str().unwrap()), (4, "partial"), "{r}");
    let (code, _) = json_run(&["motion", "index", s(&v), "--json"]);
    assert_eq!(code, 2);
    assert_eq!(std::fs::read(&ip).unwrap(), &good[..20]);
    std::fs::write(&ip, &good).unwrap();
    // Stale (another setting): rebuilt in place.
    let r = index_ok(&v, &["--max-side", "640"]);
    assert_eq!(r["index"]["status"], json!("built"));
    let names_now = names(&d);
    assert!(!names_now.iter().any(|n| n.ends_with(".part")), "{names_now:?}");
}

/// R1: concurrent writers never interleave: each finishes or is refused at the lock, the index
/// left is whole and fresh, and no temporary file is left.
#[test]
fn concurrent_writers_never_interleave() {
    let d = tmp("motion_query_safety", "concurrent");
    let v = d.join("clip.mp4");
    clip(&v, 30, 40);
    let kids: Vec<std::process::Child> = (0..4)
        .map(|_| {
            std::process::Command::new(BIN)
                .args(["motion", "index", s(&v), "--force", "--json"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut ok = 0;
    for k in kids {
        let o = k.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        match o.status.code() {
            Some(0) => ok += 1,
            Some(1) => assert!(text.contains("lock") || text.contains("appeared") || text.contains("changed"), "{text}"),
            c => panic!("{c:?}: {text}"),
        }
    }
    assert!(ok >= 1);
    assert_eq!(names(&d), ["clip.mp4", "clip.mp4.retina-motion-index", "clip.mp4.retina-motion-index.lock"]);
    let (code, r) = json_run(&["motion", "query", s(&v), "--frames", "0..4", "--out", s(&d.join("ev")), "--json"]);
    assert_eq!((code, r["index"]["status"].as_str()), (0, Some("fresh")), "{r}");
}

fn build(v: &Path, ip: &Path, force: bool) -> BuildOpts {
    BuildOpts {
        input: v.to_path_buf(),
        media: None,
        index: Some(ip.to_path_buf()),
        targets: vec![],
        method: None,
        max_side: None,
        force,
        protect: Default::default(),
    }
}

/// R1: a destination that appears, is replaced or changes between the check and the
/// publication is never replaced; the run fails and leaves no temporary file.
#[test]
fn late_and_changed_destinations_are_never_replaced() {
    let d = tmp("motion_query_safety", "late");
    let v = d.join("clip.mp4");
    clip(&v, 30, 40);
    // Absent when checked, a user file when publishing.
    let ip = d.join("a.idx");
    let hook = |s: Stage| {
        if s == Stage::BeforePublish {
            std::fs::write(d.join("a.idx"), b"user file that appeared").unwrap();
        }
    };
    let e = index::index_cmd_with(&build(&v, &ip, false), None, Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("appeared"), "{e:#}");
    assert_eq!(std::fs::read(&ip).unwrap(), b"user file that appeared");
    // A Retina index when checked, a user file renamed over it, or the index changed in place.
    let ip = d.join("b.idx");
    index_ok(&v, &["--index", s(&ip)]);
    let hook = |s: Stage| {
        if s == Stage::BeforePublish {
            std::fs::write(d.join("user"), b"user file renamed over it").unwrap();
            std::fs::rename(d.join("user"), d.join("b.idx")).unwrap();
        }
    };
    let e = index::index_cmd_with(&build(&v, &ip, true), None, Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("changed since it was checked"), "{e:#}");
    assert_eq!(std::fs::read(&ip).unwrap(), b"user file renamed over it");
    let ip = d.join("c.idx");
    index_ok(&v, &["--index", s(&ip)]);
    let hook = |s: Stage| {
        if s == Stage::BeforePublish {
            let mut f = std::fs::OpenOptions::new().append(true).open(d.join("c.idx")).unwrap();
            std::io::Write::write_all(&mut f, b"appended").unwrap();
        }
    };
    let e = index::index_cmd_with(&build(&v, &ip, true), None, Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("changed since it was checked"), "{e:#}");
    assert!(std::fs::read(&ip).unwrap().ends_with(b"appended"));
    assert!(!names(&d).iter().any(|n| n.ends_with(".part")), "{:?}", names(&d));
    // A read-only directory: the lock cannot be made, the run fails (exit 1), nothing is created.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro = d.join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(ro.join("probe"), b"x").is_err() {
            let (code, _) = json_run(&["motion", "index", s(&v), "--index", s(&ro.join("x.idx")), "--json"]);
            assert_eq!(code, 1);
            assert!(names(&ro).is_empty());
        }
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A missing parent directory fails early, creating nothing.
    let (code, _) = json_run(&["motion", "index", s(&v), "--index", s(&d.join("missing/x.idx")), "--json"]);
    assert_eq!(code, 1);
    assert!(!d.join("missing").exists());
}

/// Mean luma of every evidence image of a query report.
fn lumas(out: &Path, r: &Value) -> Vec<f64> {
    r["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(out.join(e["file"].as_str().unwrap())).unwrap()));
            let mut rd = dec.read_info().unwrap();
            let mut buf = vec![0; rd.output_buffer_size()];
            let info = rd.next_frame(&mut buf).unwrap();
            buf.truncate(info.buffer_size());
            buf.iter().map(|&x| x as f64).sum::<f64>() / buf.len() as f64
        })
        .collect()
}

/// A query under a swap: coherent images of the indexed (dark) file, or a failure that left
/// nothing at --out and no staging directory.
fn coherent_or_failed(r: anyhow::Result<(Value, i32)>, out: &Path, d: &Path) {
    match r {
        Ok((r, 0)) => {
            let l = lumas(out, &r);
            assert!(!l.is_empty() && l.iter().all(|&x| x < 128.0), "only the indexed (dark) file's pixels: {l:?}");
        }
        Ok((r, code)) => panic!("{code}: {r}"),
        Err(e) => {
            let m = format!("{e:#}");
            assert!(m.contains("changed in place") || m.contains("was replaced"), "{m}");
            assert!(!out.exists() && !names(d).iter().any(|n| n.contains("retina-query") || n.ends_with(".part")), "{:?}", names(d));
        }
    }
}

/// A dark clip A (indexed) and a bright clip B with the same timestamps, in a new directory.
fn ab(name: &str) -> (PathBuf, PathBuf, Vec<u8>) {
    let d = tmp("motion_query_safety", name);
    clip(&d.join("A.mp4"), 30, 40);
    clip(&d.join("B.mp4"), 30, 215);
    std::fs::copy(d.join("A.mp4"), d.join("clip.mp4")).unwrap();
    index_ok(&d.join("clip.mp4"), &[]);
    let b = std::fs::read(d.join("B.mp4")).unwrap();
    (d.clone(), d.join("clip.mp4"), b)
}

fn qopts(v: &Path, out: &Path, reindex: bool) -> query::Opts {
    query::Opts {
        input: Some(v.to_path_buf()),
        window: Some("0.2..0.6".into()),
        max_images: Some(4),
        out: Some(out.to_path_buf()),
        reindex,
        ..Default::default()
    }
}

/// R2: the media renamed or rewritten between hashing and decoding, and swapped back, never
/// gives images of another file than the index describes: either coherent images of the
/// indexed file, or a failure with nothing at --out.
#[test]
fn swapped_media_never_mixes_sources() {
    // Renamed over (B in after hashing), and back (A again after decoding): the run reads the
    // file it held, so its images are A's (dark), and the index (A's) is fresh.
    let (d, v, _) = ab("swap-rename");
    std::fs::copy(d.join("A.mp4"), d.join("A2.mp4")).unwrap();
    let hook = |s: Stage| match s {
        Stage::Hashed => {
            std::fs::copy(d.join("B.mp4"), d.join("t")).unwrap();
            std::fs::rename(d.join("t"), d.join("clip.mp4")).unwrap();
        }
        Stage::Decoded => {
            std::fs::copy(d.join("A2.mp4"), d.join("t")).unwrap();
            std::fs::rename(d.join("t"), d.join("clip.mp4")).unwrap();
        }
        _ => {}
    };
    let out = d.join("ev-rename");
    coherent_or_failed(query::query_with(&qopts(&v, &out, false), Some(&hook)), &out, &d);
    // Rewritten in place after hashing: the held file changed, the run fails, nothing written.
    let (d, v, b) = ab("swap-inplace");
    let hook = |s: Stage| {
        if s == Stage::Hashed {
            std::fs::write(d.join("clip.mp4"), &b).unwrap();
        }
    };
    let out = d.join("ev-inplace");
    let e = query::query_with(&qopts(&v, &out, false), Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("changed in place"), "{e:#}");
    assert!(!out.exists() && !names(&d).iter().any(|n| n.contains("retina-query")));
    // Rewritten in place and back (A-B-A on the same file): the change time moved; it fails.
    let (d, v, b) = ab("swap-aba");
    let a = std::fs::read(d.join("A.mp4")).unwrap();
    let hook = |s: Stage| match s {
        Stage::Hashed => std::fs::write(d.join("clip.mp4"), &b).unwrap(),
        Stage::Decoded => std::fs::write(d.join("clip.mp4"), &a).unwrap(),
        _ => {}
    };
    let out = d.join("ev-aba");
    let e = query::query_with(&qopts(&v, &out, false), Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("changed in place"), "{e:#}");
    assert!(!out.exists());
    // --reindex: the rebuild reads the query's held file, so a rename after hashing still gives
    // one source; a rewrite in place during the rebuild fails it, and no index is written.
    let (d, v, _) = ab("swap-reindex");
    std::fs::remove_file(d.join("clip.mp4.retina-motion-index")).unwrap();
    let hook = |s: Stage| {
        if s == Stage::Hashed && d.join("B.mp4").exists() {
            std::fs::rename(d.join("B.mp4"), d.join("clip.mp4")).unwrap();
        }
    };
    let out = d.join("ev-reindex");
    coherent_or_failed(query::query_with(&qopts(&v, &out, true), Some(&hook)), &out, &d);
    // Whatever index is left describes a file that is no longer at the path, or none was
    // written: the next query refuses it.
    let (code, r) = json_run(&["motion", "query", s(&v), "--frames", "0..4", "--out", s(&d.join("after")), "--json"]);
    assert_eq!(code, 4, "{r}");
    let (d, v, b) = ab("swap-build");
    let ip = d.join("clip.mp4.retina-motion-index");
    let before = std::fs::read(&ip).unwrap();
    let hook = |s: Stage| {
        if s == Stage::Analysed {
            std::fs::write(d.join("clip.mp4"), &b).unwrap();
        }
    };
    let e = index::index_cmd_with(&build(&v, &ip, true), None, Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("changed in place"), "{e:#}");
    assert_eq!(std::fs::read(&ip).unwrap(), before, "the old index is kept");
    // A rename over the media during the build: the analysis read the held file, but the path
    // no longer names it, so nothing is written.
    let (d, v, _) = ab("swap-build-rename");
    let ip = d.join("clip.mp4.retina-motion-index");
    let before = std::fs::read(&ip).unwrap();
    let hook = |s: Stage| {
        if s == Stage::Held {
            std::fs::rename(d.join("B.mp4"), d.join("clip.mp4")).unwrap();
        }
    };
    let e = index::index_cmd_with(&build(&v, &ip, true), None, Some(&hook)).unwrap_err();
    assert!(format!("{e:#}").contains("was replaced"), "{e:#}");
    assert!(!names(&d).iter().any(|n| n.ends_with(".part")));
    assert_eq!(std::fs::read(&ip).unwrap(), before);
}

/// Deterministic noise at 1920x1080 (each sample from a xorshift sequence), raw 4:2:0 encoded
/// by Retina's own front end at 100 Mbit/s.
fn noise_clip(path: &Path, n: u32) {
    noise_clip_sized(path, n, 1920, 1080);
}

fn noise_clip_sized(path: &Path, n: u32, w: usize, h: usize) {
    let raw = path.with_extension("yuv");
    let mut data = Vec::with_capacity(w * h * 3 / 2 * n as usize);
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..(w * h * 3 / 2 * n as usize) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        data.push(16 + ((x >> 24) % 220) as u8);
    }
    std::fs::write(&raw, &data).unwrap();
    let size = format!("{w}x{h}");
    let o = run(&["-y", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", &size, "-r", "30", "-i", s(&raw), "-c:v", "libx264", "-b:v", "100M", s(path)]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::remove_file(&raw).unwrap();
}

/// R3: under a tiny byte limit, a query on large noisy pictures encodes each candidate only until
/// it passes the limit, keeps none of them, and writes nothing; an exact limit still admits the
/// image that fills it.
#[test]
fn tiny_byte_limits_bound_the_work_on_large_pictures() {
    let d = tmp("motion_query_safety", "noise");
    let v = d.join("noise.mp4");
    noise_clip(&v, 3);
    index_ok(&v, &[]);
    let (code, r) = json_run(&["motion", "query", s(&v), "--max-images", "64", "--max-bytes", "1000", "--out", s(&d.join("tiny")), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!((r["budget"]["images"].as_u64(), r["budget"]["bytes"].as_u64()), (Some(0), Some(0)));
    assert_eq!(r["cost"]["encoded_bytes"]["cache_peak"].as_u64(), Some(0), "nothing that cannot fit is kept");
    assert!(r["cost"]["encoded_bytes_kept"].as_u64().unwrap() <= 1000, "at most the image in progress, up to the cap: {}", r["cost"]);
    for o in r["omitted"].as_array().unwrap() {
        if o["reason"] == "max_bytes" {
            assert_eq!(o["bytes_at_least"], json!(1001), "{o}");
            assert!(o["bytes"].is_null());
        }
    }
    assert!(r["omitted_by_reason"]["max_bytes"].as_u64().unwrap() >= 1);
    assert_eq!(r["omitted_total"].as_u64().unwrap(), r["candidates_total"].as_u64().unwrap());
    // Noise does not compress: a 1080p crop is megabytes; with 1000 bytes the run stays small.
    assert!(r["cost"]["max_rss_kib"].as_u64().unwrap() < 700 << 10, "{}", r["cost"]);
    // The first candidate alone: its exact size admits it, one byte less does not.
    let (_, big) = json_run(&["motion", "query", s(&v), "--max-images", "1", "--max-bytes", "100000000", "--out", s(&d.join("one")), "--json"]);
    let size = big["evidence"].as_array().unwrap().iter().find(|e| e["rank"] == json!(0)).unwrap()["bytes"].as_u64().unwrap();
    let (_, exact) = json_run(&["motion", "query", s(&v), "--max-images", "1", "--max-bytes", &size.to_string(), "--out", s(&d.join("exact")), "--json"]);
    assert_eq!(exact["budget"]["bytes"].as_u64(), Some(size));
    assert_eq!(lumas(&d.join("exact"), &exact).len(), 1, "the image that fills the limit exactly is a whole PNG");
    let (_, less) = json_run(&["motion", "query", s(&v), "--max-images", "1", "--max-bytes", &(size - 1).to_string(), "--out", s(&d.join("less")), "--json"]);
    // Rank 0 no longer fits (it needs at least its size); a smaller candidate after it may.
    assert!(less["evidence"].as_array().unwrap().iter().all(|e| e["rank"] != json!(0)), "{}", less["evidence"]);
    assert_eq!(less["omitted"][0]["rank"], json!(0));
    assert_eq!(less["omitted"][0]["bytes_at_least"], json!(size));
}

/// R3 and R4: overlapping critical windows over many frames are counted, not materialised: the
/// totals cover every distinct candidate, and each critical frame once.
#[test]
fn long_critical_windows_are_counted_exactly() {
    let d = tmp("motion_query_safety", "critical");
    let v = d.join("long.mp4");
    // 3000 frames at 50 fps (60 s), 64x64.
    encode_av(
        &v,
        64,
        64,
        50,
        3000,
        |f, img| {
            fill(img, 0, 0, 64, 64, [60, 60, 60]);
            fill(img, (f as usize) % 48, 20, 16, 16, [220, 220, 220]);
        },
        None,
    );
    index_ok(&v, &[]);
    let ev = d.join("ev");
    let mut a = vec!["motion", "query", s(&v), "--max-images", "2", "--out", s(&ev), "--json"];
    for _ in 0..16 {
        a.extend_from_slice(&["--critical", "0..40"]);
    }
    let (code, r) = json_run(&a);
    assert_eq!(code, 0, "{r}");
    // Frames on screen at some time in [0, 40] s at 50 fps: 0..=2000.
    assert_eq!(r["critical_frames_total"], json!(2001));
    let total = r["candidates_total"].as_u64().unwrap();
    assert!(total >= 2001, "{total}");
    assert_eq!(r["omitted_total"].as_u64().unwrap() + r["budget"]["images"].as_u64().unwrap(), total);
    assert!(r["candidates_listed"].as_u64().unwrap() <= 280);
    let by: u64 = r["omitted_by_reason"].as_object().unwrap().values().map(|v| v.as_u64().unwrap()).sum();
    assert_eq!(by, r["omitted_total"].as_u64().unwrap());
    assert!(r["omitted_by_reason"]["max_images"].as_u64().unwrap() >= 1999);
    // A whole-recording query: every frame is a candidate (the ordered crops), counted.
    let (code, r) = json_run(&["motion", "query", s(&v), "--max-images", "3", "--include", "ordered_crops", "--out", s(&d.join("all")), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["candidates_total"], json!(3000));
    assert_eq!(r["omitted_total"], json!(2997));
    assert!(r["cost"]["max_rss_kib"].as_u64().unwrap() < 300 << 10, "{}", r["cost"]);
}

/// Rewrites an index with a change, keeping a valid header (length and hash).
fn rewrite(ip: &Path, f: impl Fn(&mut index::Index)) {
    let mut ix = index::decode(&std::fs::read(ip).unwrap()).unwrap();
    f(&mut ix);
    std::fs::write(ip, index::encode(&ix).unwrap()).unwrap();
}

/// R5: an index whose picture size differs from the decoder's is refused before anything is
/// encoded; a rotated video's crops are in its displayed pixels and match their sizes.
#[test]
fn picture_sizes_are_checked_against_the_decoder() {
    let d = tmp("motion_query_safety", "dims");
    let v = d.join("clip.mp4");
    clip(&v, 30, 40);
    index_ok(&v, &[]);
    let ip = d.join("clip.mp4.retina-motion-index");
    rewrite(&ip, |ix| (ix.media.width, ix.media.height) = (4000, 4000));
    let (code, r) = json_run(&["motion", "query", s(&v), "--max-images", "3", "--out", s(&d.join("ev")), "--json"]);
    assert_eq!(code, 1, "{r}");
    assert!(r["error"].as_str().unwrap().contains("the decoder sees 160x120 pictures and the index 4000x4000"), "{r}");
    assert!(!d.join("ev").exists());
    // A video whose track matrix rotates it 90 degrees: 128x72 coded, 72x128 displayed.
    let rot = d.join("rot.mov");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hevc10_rot90.mov"), &rot).unwrap();
    index_ok(&rot, &[]);
    let out = d.join("rot-ev");
    let (code, r) = json_run(&["motion", "query", s(&rot), "--max-images", "6", "--out", s(&out), "--json"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!((r["media"]["width"].as_u64(), r["media"]["height"].as_u64()), (Some(72), Some(128)));
    for e in r["evidence"].as_array().unwrap() {
        let c: Vec<u64> = e["crop"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap()).collect();
        assert!(c[0] + c[2] <= 72 && c[1] + c[3] <= 128, "{e}");
        let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(out.join(e["file"].as_str().unwrap())).unwrap()));
        let info = dec.read_info().unwrap().info().clone();
        assert_eq!([info.width as u64, info.height as u64], [e["size"][0].as_u64().unwrap(), e["size"][1].as_u64().unwrap()]);
        if e["kind"] == "crop" {
            assert_eq!([c[2], c[3]], [info.width as u64, info.height as u64], "{e}");
        }
    }
}

/// R6: a window the tracker never analysed is `not_analysed`; one across its frontier is
/// `partial` with that reason, and with the cut list's reason too when both apply.
#[test]
fn windows_past_the_analysed_range_are_not_analysed() {
    let d = tmp("motion_query_safety", "coverage");
    let v = d.join("clip.mp4");
    clip(&v, 60, 40);
    index_ok(&v, &[]);
    let ip = d.join("clip.mp4.retina-motion-index");
    rewrite(&ip, |ix| {
        let c = &mut ix.coverage.track;
        c.status = "partial".into();
        c.frames = [0, 40];
        c.complete_until = 30;
        c.listed = 1000;
        c.total = 1200;
        c.why = Some("cut and limited".into());
    });
    let cov = |frames: &str, tag: &str| {
        let (code, r) = json_run(&["motion", "query", s(&v), "--frames", frames, "--max-images", "1", "--out", s(&d.join(tag)), "--json"]);
        assert_eq!(code, 0, "{r}");
        r["moments"][0]["coverage"]["alert_lists"]["track"].clone()
    };
    let late = cov("45..55", "late");
    assert_eq!(late["status"], json!("not_analysed"), "{late}");
    assert!(late["why"].as_str().unwrap().contains("wholly past"), "{late}");
    let across = cov("35..45", "across");
    assert_eq!(across["status"], json!("partial"));
    let w = across["why"].as_str().unwrap();
    assert!(w.contains("frames from 40 on were not analysed") && w.contains("listed 1000 of 1200"), "{w}");
    let cut = cov("25..35", "cut");
    let w = cut["why"].as_str().unwrap();
    assert!(w.contains("listed 1000 of 1200") && !w.contains("not analysed"), "{w}");
    assert_eq!(cov("5..15", "early")["status"], json!("complete"));
}

/// Every file under `d`, with its SHA-256 (relative names, sorted).
fn tree(d: &Path) -> Vec<(String, String)> {
    let mut v = vec![];
    let mut stack = vec![d.to_path_buf()];
    while let Some(x) = stack.pop() {
        for e in std::fs::read_dir(&x).unwrap() {
            let p = e.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(d).unwrap().to_string_lossy().into_owned();
            if m.is_dir() {
                stack.push(p);
                v.push((rel, "dir".into()));
            } else if m.is_file() {
                v.push((rel, sha(&p)));
            } else {
                v.push((rel, "link".into()));
            }
        }
    }
    v.sort();
    v
}

/// Re-review: an index (and its lock) is never written anywhere inside a published evidence
/// directory, in `images/` or below, whatever the path's spelling; the refusal comes before any
/// lock or temporary file, and the evidence keeps every file and byte.
#[test]
fn published_evidence_trees_are_never_written_into() {
    let d = tmp("motion_query_safety", "evidence-tree");
    let v = d.join("clip.mp4");
    clip(&v, 30, 40);
    index_ok(&v, &[]);
    let ev = d.join("ev");
    let (code, r) = json_run(&["motion", "query", s(&v), "--frames", "0..10", "--max-images", "3", "--out", s(&ev), "--json"]);
    assert_eq!(code, 0, "{r}");
    std::fs::create_dir(ev.join("images").join("sub")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(ev.join("images"), d.join("alias")).unwrap();
    let before = tree(&ev);
    let top = names(&d);
    let mut paths = vec![
        ev.join("images").join("x.idx"),
        ev.join("images").join("sub").join("x.idx"),
        ev.join("images").join("missing").join("x.idx"),
        ev.join("images").join("sub").join("..").join("y.idx"),
        ev.join(".").join("images").join("z.idx"),
        ev.join("w.idx"),
    ];
    if cfg!(unix) {
        paths.push(d.join("alias").join("x.idx"));
        paths.push(d.join("alias").join("sub").join("x.idx"));
    }
    for p in &paths {
        for args in [
            vec!["motion", "index", s(&v), "--index", s(p), "--json"],
            vec!["motion", "index", s(&v), "--index", s(p), "--force", "--json"],
            vec!["motion", "query", s(&v), "--index", s(p), "--reindex", "--frames", "0..4", "--out", s(&d.join("never")), "--json"],
        ] {
            let (code, r) = json_run(&args);
            assert_eq!(code, 2, "{args:?}: {r}");
            assert!(r["error"].as_str().unwrap().contains("inside a published evidence directory"), "{args:?}: {r}");
            assert_eq!(tree(&ev), before, "{args:?}");
            assert_eq!(names(&d), top, "{args:?}");
        }
    }
    // Beside the evidence (not inside it), an index may still be written.
    index_ok(&v, &["--index", s(&d.join("beside.idx"))]);
    assert_eq!(tree(&ev), before);
}

/// A 160x120 session of 90 frames with one region on target `box`, two anchors and a trace of
/// markers and runs on that target (written here, numbers chosen by hand).
fn box_session(d: &Path) -> PathBuf {
    let s_dir = d.join("s");
    std::fs::create_dir_all(&s_dir).unwrap();
    clip(&s_dir.join("clip.mp4"), 90, 40);
    std::fs::write(
        s_dir.join("session.json"),
        r#"{"schema":"motion/0.1","mode":"realtime_device","clock":{"kind":"monotonic","description":"test clock"},
 "media":"clip.mp4","events":"events.jsonl","viewport":{"width":160,"height":120},
 "coordinates":{"origin":"top_left","units":"px","y":"down"},
 "capture":{"permission":"not_required","scope":"target_only","source":"offscreen_render"},
 "animations":["slide"],
 "anchors":[{"engine_s":20.1,"media_pts_s":0.1,"reference":"a","uncertainty_s":0.002},{"engine_s":22.9,"media_pts_s":2.9,"reference":"b","uncertainty_s":0.002}],
 "regions":[{"id":"boxr","bbox_px":[0,40,160,40],"target":"box"}]}
"#,
    )
    .unwrap();
    std::fs::write(
        s_dir.join("events.jsonl"),
        r#"{"ev":"marker","name":"start","t":20.0}
{"dur":0.6,"ev":"anim_start","id":"slide","run":1,"t":20.4,"target":"box"}
{"ev":"anim_end","id":"slide","interrupted":false,"run":1,"t":21.0}
{"ev":"marker","name":"tap","t":21.2}
{"dur":0.8,"ev":"anim_start","id":"slide","run":2,"t":21.5,"target":"box"}
{"ev":"anim_end","id":"slide","interrupted":false,"run":2,"t":22.3}
{"ev":"marker","name":"end","t":22.8}
"#,
    )
    .unwrap();
    s_dir
}

/// N2: the held manifest and trace are read from their start by every stage, whatever the
/// offset their open file shares with a duplicated handle (as an open of `/dev/fd/N` shares it on
/// macOS): validation, cadence and track see the same session as from the paths, for normal,
/// empty, missing and malformed inputs, and an index built from parked handles equals one built
/// from the paths byte for byte.
#[test]
fn held_files_are_read_from_their_start_whatever_their_shared_offset() {
    use retina::motion::{pin::Pins, validate};
    use std::io::{Seek, SeekFrom};
    use std::sync::Arc;
    let d = tmp("motion_query_safety", "held-offsets");
    let sd = box_session(&d);
    let (man, ev) = (sd.join("session.json"), sd.join("events.jsonl"));
    let good_man = std::fs::read(&man).unwrap();
    let good_ev = std::fs::read(&ev).unwrap();
    // A handle held open, with its offset (shared with a duplicate) parked at the end.
    let parked = |p: &Path| -> Option<(Arc<std::fs::File>, std::fs::File)> {
        let f = std::fs::File::open(p).ok()?;
        let mut dup = f.try_clone().unwrap();
        dup.seek(SeekFrom::End(0)).unwrap();
        Some((Arc::new(f), dup))
    };
    let cases: [(&str, &[u8], Option<&[u8]>); 6] = [
        ("normal", &good_man, Some(&good_ev)),
        ("empty trace", &good_man, Some(b"")),
        ("malformed trace", &good_man, Some(b"{\"ev\":\"marker\",\"t\":\nnot json\n")),
        ("missing trace", &good_man, None),
        ("empty manifest", b"", Some(&good_ev)),
        ("malformed manifest", b"{\"schema\": \"motion/0.1\",", Some(&good_ev)),
    ];
    for (what, m, e) in cases {
        std::fs::write(&man, m).unwrap();
        match e {
            Some(e) => std::fs::write(&ev, e).unwrap(),
            None => {
                let _ = std::fs::remove_file(&ev);
            }
        }
        let opts = |pinned| validate::Opts { input: sd.clone(), media: None, timeline: true, pinned };
        let (want, ok) = validate::validate(&opts(None)).unwrap();
        let (hm, _dm) = parked(&man).unzip();
        let (ht, mut dt) = parked(&ev).unzip();
        let pinned = validate::Pinned { manifest: hm, media: None, trace: ht };
        for round in 0..2 {
            let (got, gok) = validate::validate(&opts(Some(pinned.clone()))).unwrap();
            assert_eq!((&got, gok), (&want, ok), "{what}, read {round}");
            if let Some(dt) = dt.as_mut() {
                assert_eq!(dt.stream_position().unwrap(), e.unwrap().len() as u64, "{what}: the shared offset is never used");
            }
        }
        if what == "normal" {
            assert!(ok, "{want}");
        }
    }
    std::fs::write(&man, &good_man).unwrap();
    std::fs::write(&ev, &good_ev).unwrap();

    // The whole index: from the paths, then from held files whose shared offsets are parked at
    // the end before every stage.
    let opts = |ip: &Path| BuildOpts {
        input: sd.clone(),
        media: None,
        index: Some(ip.to_path_buf()),
        targets: vec![],
        method: None,
        max_side: None,
        force: false,
        protect: Default::default(),
    };
    let (a, code) = index::index_cmd_with(&opts(&d.join("a.idx")), None, None).unwrap();
    assert_eq!(code, 0, "{a}");
    let src = index::resolve(&sd, None).unwrap();
    let pins = Pins::open(&src).unwrap();
    let dups: Vec<std::fs::File> =
        [Some(&pins.media), pins.manifest.as_ref(), pins.trace.as_ref()].into_iter().flatten().map(|p| p.file.try_clone().unwrap()).collect();
    assert_eq!(dups.len(), 3);
    let park = || {
        for mut f in dups.iter() {
            f.seek(SeekFrom::End(0)).unwrap();
        }
    };
    park();
    let hook = |_s: Stage| park();
    let (b, code) = index::index_cmd_with(&opts(&d.join("b.idx")), Some(&pins), Some(&hook)).unwrap();
    assert_eq!(code, 0, "{b}");
    let (ia, ib) = (std::fs::read(d.join("a.idx")).unwrap(), std::fs::read(d.join("b.idx")).unwrap());
    assert_eq!(ia, ib, "the index from parked handles equals the one from the paths");
    let ix = index::decode(&ib).unwrap();
    assert_eq!(ix.coverage.track.status, "complete", "{:?}", ix.coverage.track);
    assert!(ix.regions.iter().any(|r| r.id == "boxr" && r.tracked), "boxr is tracked");
    assert_eq!(ix.trace.as_ref().map(|t| (t.alignment.as_str(), t.runs.len())), Some(("aligned", 2)));
    assert_eq!(ix.media.pts.len(), 90);
    // query --reindex from parked handles too: rebuilt, and the same index.
    std::fs::write(d.join("c.idx"), &ib[..40]).unwrap();
    let qo = query::Opts {
        input: Some(sd.clone()),
        index: Some(d.join("c.idx")),
        frames: Some("0..10".into()),
        max_images: Some(2),
        out: Some(d.join("q")),
        reindex: true,
        ..Default::default()
    };
    let (r, code) = query::query_with(&qo, Some(&hook)).unwrap();
    assert_eq!((code, r["index"]["status"].as_str()), (0, Some("rebuilt")), "{r}");
    assert_eq!(std::fs::read(d.join("c.idx")).unwrap(), ia);
}

/// Mean absolute difference between a PNG of a whole frame and that frame decoded by the
/// command line to RGB (an independent conversion).
fn frame_mae(v: &Path, k: u64, png_path: &Path, w: usize, h: usize) -> f64 {
    let raw = png_path.with_extension("rgb");
    let o = run(&["-v", "error", "-y", "-i", s(v), "-vf", &format!("select=eq(n\\,{k})"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", s(&raw)]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let want = std::fs::read(&raw).unwrap();
    std::fs::remove_file(&raw).unwrap();
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(png_path).unwrap()));
    let mut rd = dec.read_info().unwrap();
    let mut buf = vec![0; rd.output_buffer_size()];
    let info = rd.next_frame(&mut buf).unwrap();
    assert_eq!((info.width as usize, info.height as usize, want.len()), (w, h, w * h * 3));
    buf.iter().zip(&want).map(|(&a, &b)| (a as f64 - b as f64).abs()).sum::<f64>() / want.len() as f64
}

/// N1: outputs far above the 64 MiB cache hold at most the cache and one image in memory. Two
/// queries on the same clip, both with a second pass, 24 and 64 images (about 130 and 270 MB):
/// the larger one's peak memory stays within 64 MiB of the smaller one's (holding every
/// re-encoded image, as 8530e55 did, adds the 140 MB between them), the reported encoded bytes
/// stay under the cache limit plus one image, and the images on disk are whole, counted as
/// reported, and the frames' pixels (re-encoded ones included).
#[test]
fn large_outputs_hold_at_most_the_cache_and_one_image() {
    let d = tmp("motion_query_safety", "large-output");
    let v = d.join("noise.mp4");
    noise_clip(&v, 48);
    index_ok(&v, &[]);
    let (code, small) = json_run(&["motion", "query", s(&v), "--max-images", "24", "--max-bytes", "1073741824", "--out", s(&d.join("some")), "--json"]);
    assert_eq!(code, 0, "{small}");
    let out = d.join("all");
    let (code, r) = json_run(&["motion", "query", s(&v), "--max-images", "64", "--max-bytes", "1073741824", "--out", s(&out), "--json"]);
    assert_eq!(code, 0, "{r}");
    let ev = r["evidence"].as_array().unwrap();
    assert_eq!(ev.len(), 49, "the overview and 48 frames");
    let total: u64 = ev.iter().map(|e| e["bytes"].as_u64().unwrap()).sum();
    assert!(total > 200 << 20, "{total} bytes: well above the cache");
    let on_disk: u64 = std::fs::read_dir(out.join("images")).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
    assert_eq!((on_disk, r["budget"]["bytes"].as_u64()), (total, Some(total)));
    for e in ev {
        assert_eq!(std::fs::metadata(out.join(e["file"].as_str().unwrap())).unwrap().len(), e["bytes"].as_u64().unwrap(), "{e}");
    }
    let c = &r["cost"];
    let some_bytes = small["budget"]["bytes"].as_u64().unwrap();
    assert!(some_bytes > 100 << 20 && total - some_bytes > 100 << 20, "{some_bytes} and {total} bytes");
    let (rss_all, rss_some) = (c["max_rss_kib"].as_u64().unwrap(), small["cost"]["max_rss_kib"].as_u64().unwrap());
    assert!(rss_all < rss_some + (64 << 10), "peak RSS {rss_all} KiB for {total} bytes against {rss_some} KiB for {some_bytes} bytes");
    let largest = ev.iter().map(|e| e["bytes"].as_u64().unwrap()).max().unwrap();
    assert!(c["images_encoded_again"].as_u64().unwrap() >= 30, "{c}");
    assert!(c["encoded_bytes"]["cache_peak"].as_u64().unwrap() <= 64 << 20, "{c}");
    assert!(c["encoded_bytes_kept"].as_u64().unwrap() <= (64 << 20) + largest, "{c}");
    // Pixels: the first image written from the cache and the last one encoded again, each
    // closer to its own frame than half its distance to the next one (noise in every plane: the
    // two RGB conversions differ in chroma upsampling and clipping, a wrong frame far more).
    let crops: Vec<&Value> = ev.iter().filter(|e| e["kind"] == "crop").collect();
    for e in [crops[0], crops[crops.len() - 1]] {
        let (k, png_path) = (e["pos"].as_u64().unwrap(), out.join(e["file"].as_str().unwrap()));
        let own = frame_mae(&v, k, &png_path, 1920, 1080);
        let other = frame_mae(&v, if k == 0 { 1 } else { k - 1 }, &png_path, 1920, 1080);
        assert!(own < other / 2.0, "{e}: mean error {own} against {other} for the next frame");
    }
    // The 24-image run's images are the same files, byte for byte.
    for e in small["evidence"].as_array().unwrap() {
        let twin = ev.iter().find(|x| x["pos"] == e["pos"] && x["kind"] == e["kind"] && x["crop"] == e["crop"]).unwrap();
        assert_eq!(sha(&d.join("some").join(e["file"].as_str().unwrap())), sha(&out.join(twin["file"].as_str().unwrap())));
    }
}

/// The private staging directory of a query publishing at `out`, if one is left.
fn staging_of(out: &Path) -> Vec<String> {
    let prefix = format!(".{}.retina-query-", out.file_name().unwrap().to_string_lossy());
    names(out.parent().unwrap()).into_iter().filter(|n| n.starts_with(&prefix)).collect()
}

/// N1: with no cache, every image is encoded a second time straight into its file, the same
/// bytes as with the cache; a write that fails in that pass, or a source changed while it runs,
/// publishes nothing and leaves no staging directory.
#[test]
fn second_pass_failures_publish_nothing() {
    let (d, v, _) = ab("second-pass");
    let o = |out: &Path| query::Opts {
        input: Some(v.clone()),
        frames: Some("0..30".into()),
        max_images: Some(8),
        out: Some(out.to_path_buf()),
        ..Default::default()
    };
    let (cached, _) = query::query_with(&o(&d.join("cached")), None).unwrap();
    let (again, _) = query::query_with_cache(&o(&d.join("again")), None, 0).unwrap();
    assert_eq!(cached["cost"]["images_encoded_again"], json!(0));
    assert_eq!(again["cost"]["images_encoded_again"], json!(8));
    assert_eq!(again["cost"]["encoded_bytes"]["cache_peak"], json!(0));
    assert!(
        again["cost"]["encoded_bytes_kept"].as_u64().unwrap()
            <= again["evidence"].as_array().unwrap().iter().map(|e| e["bytes"].as_u64().unwrap()).max().unwrap()
    );
    assert_eq!(tree(&d.join("cached")), tree(&d.join("again")), "the same files and bytes");
    let listing = names(&d);

    // The images directory replaced by a file once the cache is written: pass 2 cannot write.
    let out = d.join("broken");
    let hook = |st: Stage| {
        if st == Stage::Staged {
            let stage = d.join(&staging_of(&out)[0]);
            std::fs::rename(stage.join("images"), stage.join("images.moved")).unwrap();
            std::fs::write(stage.join("images"), b"not a directory").unwrap();
        }
    };
    let e = query::query_with_cache(&o(&out), Some(&hook), 0).unwrap_err();
    assert!(format!("{e:#}").contains("could not be written"), "{e:#}");
    assert!(!out.exists());
    assert_eq!(names(&d), listing);

    // Half the images cached, then the media rewritten in place after the first re-encoded one.
    let out = d.join("changed");
    let n = std::cell::Cell::new(0);
    let hook = |st: Stage| {
        if st == Stage::Reencoded {
            n.set(n.get() + 1);
            if n.get() == 1 {
                let b = std::fs::read(d.join("B.mp4")).unwrap();
                std::fs::OpenOptions::new().write(true).open(&v).and_then(|mut f| std::io::Write::write_all(&mut f, &b)).unwrap();
            }
        }
    };
    let small = cached["evidence"].as_array().unwrap().iter().map(|e| e["bytes"].as_u64().unwrap()).sum::<u64>() / 2;
    let e = query::query_with_cache(&o(&out), Some(&hook), small).unwrap_err();
    assert!(format!("{e:#}").contains("changed in place"), "{e:#}");
    assert!(!out.exists() && staging_of(&out).is_empty());
    assert_eq!(names(&d), listing);

    // B renamed over the media during pass 2: the run reads the file it holds, and fails at
    // the last check (the held file lost its name), or would show only A's pixels.
    let (d, v, _) = ab("second-pass-rename");
    let o = |out: &Path| query::Opts {
        input: Some(v.clone()),
        frames: Some("0..30".into()),
        max_images: Some(8),
        out: Some(out.to_path_buf()),
        ..Default::default()
    };
    let out = d.join("renamed");
    let n = std::cell::Cell::new(0);
    let hook = |st: Stage| {
        if st == Stage::Reencoded {
            n.set(n.get() + 1);
            if n.get() == 1 {
                std::fs::copy(d.join("B.mp4"), d.join("t")).unwrap();
                std::fs::rename(d.join("t"), &v).unwrap();
            }
        }
    };
    coherent_or_failed(query::query_with_cache(&o(&out), Some(&hook), 0), &out, &d);
    assert!(n.get() >= 1, "pass 2 ran");
    assert!(staging_of(&out).is_empty());
}
