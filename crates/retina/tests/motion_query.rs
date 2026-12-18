//! Retina Motion RM-05: `retina motion index` and `retina motion query` on the synthetic controls
//! (`motion-rm05`), against the acceptance criteria of bench/motion/rm05/README.md. The truth the
//! renderer exports (`labels/`) and the renderer's own pictures (`Case::draw`) are read here, after
//! the runs; no session references them and no command reads them. Every fixture is generated here.
mod common;
use common::*;
use retina::motion::rm05::{self, Case};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Set {
    dir: PathBuf,
    cases: Vec<Case>,
    /// The portfolio's index report.
    portfolio_index: Value,
}

/// The development set, generated once and indexed once per scene (each `motion index` is a
/// process of its own).
fn set() -> &'static Set {
    static SET: OnceLock<Set> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_query", "set");
        // The 60 s 720p measurement scene is left to scripts/motion_rm05_eval.py.
        rm05::write_some(&dir, 1, |c| c.name != "long-run-720p").unwrap();
        let mut portfolio_index = Value::Null;
        for name in ["portfolio-run-02", "repeat-overlap", "quiet-gaps", "anchors-contradictory", "anchors-one", "bare-vfr-reorder/clip.mp4"] {
            let (code, r) = json_run(&["motion", "index", s(&dir.join(name)), "--json"]);
            assert_eq!(code, 0, "{name}: {r}");
            if name == "portfolio-run-02" {
                portfolio_index = r;
            }
        }
        Set { dir, cases: rm05::cases_for(1).unwrap(), portfolio_index }
    })
}

fn case(name: &str) -> &'static Case {
    set().cases.iter().find(|c| c.name == name).unwrap()
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn out_dir(name: &str) -> PathBuf {
    let d = tmp("motion_query", name);
    d.join("ev")
}

/// Runs a query writing to `out`; returns (exit status, report).
fn query(input: &Path, out: &Path, extra: &[&str]) -> (i32, Value) {
    let mut a = vec!["motion", "query", s(input), "--out", s(out), "--json"];
    a.extend_from_slice(extra);
    json_run(&a)
}

fn luma(img: &retina::util::Rgb) -> Vec<f64> {
    img.data.chunks_exact(3).map(|p| (p[0] as f64 + p[1] as f64 + p[2] as f64) / 3.0).collect()
}

fn mae(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f64>() / a.len().max(1) as f64
}

fn read_png(p: &Path) -> retina::util::Rgb {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).unwrap()));
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    assert_eq!((info.color_type, info.bit_depth), (png::ColorType::Rgb, png::BitDepth::Eight), "{}", p.display());
    buf.truncate(info.buffer_size());
    retina::util::Rgb { w: info.width as usize, h: info.height as usize, data: buf }
}

/// The drawn picture of slot `k` at an evidence entry's crop (or scaled like the overview).
fn drawn(c: &Case, k: usize, e: &Value) -> Vec<f64> {
    let img = c.draw(k);
    if e["kind"] == "overview" {
        let sz = e["size"].as_array().unwrap();
        return luma(&img.resize(sz[0].as_u64().unwrap() as usize, sz[1].as_u64().unwrap() as usize));
    }
    let r: Vec<i32> = e["crop"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap() as i32).collect();
    luma(&img.crop(&retina::util::Rect::new(r[0], r[1], r[0] + r[2], r[1] + r[3])))
}

/// Criteria 4, 5 and 10 for one query: what is on disk (counted independently), each image's
/// pixels against the renderer's slot and its neighbours, timestamps, order and coverage.
fn check(c: &Case, out: &Path, r: &Value) {
    let imgs: Vec<PathBuf> = std::fs::read_dir(out.join("images")).unwrap().map(|e| e.unwrap().path()).collect();
    let bytes: u64 = imgs.iter().map(|p| std::fs::metadata(p).unwrap().len()).sum();
    let b = &r["budget"];
    assert!(imgs.len() as u64 <= b["max_images"].as_u64().unwrap(), "{r}");
    assert!(bytes <= b["max_bytes"].as_u64().unwrap(), "{bytes} {r}");
    assert_eq!((imgs.len() as u64, bytes), (b["images"].as_u64().unwrap(), b["bytes"].as_u64().unwrap()));
    let ev = r["evidence"].as_array().unwrap();
    assert_eq!(ev.len(), imgs.len());
    let pts = c.pts_ticks();
    let meta = std::fs::read(out.join("evidence.json")).unwrap();
    assert_eq!(meta.len() as u64, r["metadata"]["bytes"].as_u64().unwrap());
    for e in ev {
        let p = out.join(e["file"].as_str().unwrap());
        assert_eq!(std::fs::metadata(&p).unwrap().len(), e["bytes"].as_u64().unwrap());
        let k = e["pos"].as_u64().unwrap() as usize;
        assert_eq!(e["pts"].as_i64().unwrap(), pts[k], "pts of slot {k}");
        let got = luma(&read_png(&p));
        let want = drawn(c, k, e);
        assert_eq!(got.len(), want.len(), "{e}");
        let err = mae(&got, &want);
        assert!(err <= 4.0, "slot {k} {}: mean error {err:.2}", e["file"]);
        for j in [k.wrapping_sub(1), k + 1] {
            if j < c.frames() {
                let other = drawn(c, j, e);
                if mae(&other, &want) > 2.0 {
                    let e2 = mae(&got, &other);
                    assert!(err < 0.5 * e2, "slot {k} looks like slot {j}: {err:.2} vs {e2:.2}");
                }
            }
        }
    }
    // Evidence is listed in display order; sequences ascend and list every skipped frame.
    let ps: Vec<u64> = ev.iter().map(|e| e["pos"].as_u64().unwrap()).collect();
    assert!(ps.windows(2).all(|w| w[0] <= w[1]));
    for sq in r["sequences"].as_array().unwrap() {
        let f: Vec<u64> = sq["frames"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        assert!(f.windows(2).all(|w| w[0] < w[1]));
        for (st, w) in sq["steps"].as_array().unwrap().iter().zip(f.windows(2)) {
            assert_eq!(st["frames_not_shown"].as_u64().unwrap(), w[1] - w[0] - 1);
        }
    }
    // Coverage counts the distinct frames shown in each window.
    for m in r["moments"].as_array().unwrap() {
        let cov = &m["coverage"];
        if m["status"] != "placed" {
            assert_eq!(cov["frames_shown"], json!(0));
            continue;
        }
        let (a, z) = (m["frames"][0].as_u64().unwrap(), m["frames"][1].as_u64().unwrap());
        let mut inside: Vec<u64> = ps.iter().copied().filter(|&k| a <= k && k < z).collect();
        inside.dedup();
        assert_eq!(cov["frames_shown"].as_u64().unwrap(), inside.len() as u64);
        assert_eq!(cov["frames"].as_u64().unwrap(), z - a);
    }
    let omitted = r["omitted_total"].as_u64().unwrap();
    assert_eq!(omitted + ev.len() as u64, r["candidates_total"].as_u64().unwrap());
    // The counted total equals the ranked list whenever the list was not cut (it holds 280).
    let listed = r["candidates_listed"].as_u64().unwrap();
    if listed < 280 {
        assert_eq!(listed, r["candidates_total"].as_u64().unwrap(), "{}", r["candidates_note"]);
    }
    let by: u64 = r["omitted_by_reason"].as_object().unwrap().values().map(|v| v.as_u64().unwrap()).sum();
    assert_eq!(by, omitted);
    if omitted > 0 {
        assert!(r["next_window"]["frames"].is_array(), "{}", r["next_window"]);
    }
    assert_eq!(r["tokens"]["measured"], json!(false));
}

/// Criterion 1 (and 5, 10): the roadmap's request.
#[test]
fn the_roadmap_request_stays_in_budget_and_shows_the_missing_title() {
    let st = set();
    let out = out_dir("roadmap");
    let (code, r) = json_run(&["motion", "query", "--request", s(&st.dir.join("request.json")), "--out", s(&out), "--json"]);
    assert_eq!(code, 0, "{r}");
    check(case("portfolio-run-02"), &out, &r);
    assert!(r["budget"]["images"].as_u64().unwrap() <= 3 && r["budget"]["bytes"].as_u64().unwrap() <= 750_000);
    let shown: Vec<u64> = r["evidence"].as_array().unwrap().iter().map(|e| e["pos"].as_u64().unwrap()).collect();
    assert!(shown.iter().any(|&k| (rm05::TITLE_MISSING[0] as u64..rm05::TITLE_MISSING[1] as u64).contains(&k)), "{shown:?}");
    let m = &r["moments"][0];
    assert_eq!(m["key"]["name"], json!("reverse-scroll-1"));
    let (a, b) = (m["frames"][0].as_u64().unwrap(), m["frames"][1].as_u64().unwrap());
    assert!(a <= 450 && 450 < b, "{m}");
    assert_eq!(m["coverage"]["alerts"]["shown"], json!(1));
}

/// Criterion 2: a new process reuses the index, decodes only from the key picture before the
/// window, runs no detector, and leaves the index as it was.
#[test]
fn a_repeated_query_reuses_the_index_without_full_decode() {
    let st = set();
    let ipath = st.dir.join("portfolio-run-02/.retina-motion-index");
    let before = std::fs::read(&ipath).unwrap();
    let mut costs = vec![];
    for i in 0..2 {
        let out = out_dir(&format!("reuse{i}"));
        let (code, r) =
            query(&st.dir.join("portfolio-run-02"), &out, &["--action", "reverse-scroll-1", "--region", "title", "--max-images", "3", "--max-bytes", "750000"]);
        assert_eq!(code, 0, "{r}");
        assert_eq!(r["index"]["status"], json!("fresh"));
        assert_eq!(r["cost"]["detector_s"], json!(0.0));
        let d = r["cost"]["decoded_samples"].as_u64().unwrap();
        assert!(d > 0 && d <= 60 + 23 && (d as f64) < 0.25 * 600.0, "decoded {d}");
        costs.push(r["cost"].clone());
    }
    assert_eq!(std::fs::read(&ipath).unwrap(), before, "a query never writes the index");
    // The build decoded every frame three times; each query far fewer.
    assert_eq!(st.portfolio_index["cost"]["decoded_frames_total"], json!(1800));
    let build_cpu = st.portfolio_index["cost"]["cpu_s"].as_f64().unwrap();
    for c in &costs {
        assert!(c["cpu_s"].as_f64().unwrap() < build_cpu / 5.0, "query {c} build {build_cpu}");
    }
}

/// A copy of one scene in a directory of its own, indexed.
fn copy_scene(name: &str, tag: &str) -> PathBuf {
    let src = set().dir.join(name);
    let dst = tmp("motion_query", tag).join(name);
    std::fs::create_dir_all(&dst).unwrap();
    for e in std::fs::read_dir(&src).unwrap() {
        let e = e.unwrap();
        if e.file_name().to_string_lossy().starts_with(".retina-motion-index") {
            continue;
        }
        std::fs::copy(e.path(), dst.join(e.file_name())).unwrap();
    }
    dst
}

fn index(input: &Path, extra: &[&str]) -> Value {
    let mut a = vec!["motion", "index", s(input), "--json"];
    a.extend_from_slice(extra);
    let (code, r) = json_run(&a);
    assert_eq!(code, 0, "{r}");
    r
}

/// Expects the query to refuse the index (exit 4) with a reason starting with `why`.
fn refused(input: &Path, extra: &[&str], why: &str) {
    let out = input.parent().unwrap().join("refused-out");
    let (code, r) = query(input, &out, extra);
    assert_eq!(code, 4, "{why}: {r}");
    let reasons: Vec<&str> = r["index"]["reasons"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(reasons.iter().any(|x| x.starts_with(why)), "{why}: {reasons:?}");
    assert!(!out.exists(), "nothing is written");
}

fn fresh(input: &Path, extra: &[&str]) {
    let out = input.parent().unwrap().join(format!("fresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let (code, r) = query(input, &out, extra);
    assert_eq!((code, r["index"]["status"].clone()), (0, json!("fresh")), "{r}");
    std::fs::remove_dir_all(&out).unwrap();
}

/// Criterion 3: every change of a source, a setting or a version makes the index stale, and
/// `motion index` makes it fresh again.
#[test]
fn changes_of_sources_settings_and_versions_invalidate_the_index() {
    let d = copy_scene("repeat-overlap", "invalidate");
    index(&d, &[]);
    fresh(&d, &["--frames", "0..4"]);
    // One byte of the media, same size.
    let media = d.join("clip.mp4");
    let orig = std::fs::read(&media).unwrap();
    let mut m = orig.clone();
    let k = m.len() - 100;
    m[k] ^= 0x01;
    std::fs::write(&media, &m).unwrap();
    assert_eq!(std::fs::metadata(&media).unwrap().len(), orig.len() as u64);
    refused(&d, &["--frames", "0..4"], "media_changed");
    std::fs::write(&media, &orig).unwrap();
    fresh(&d, &["--frames", "0..4"]);
    // The manifest, and the trace.
    let man = d.join("session.json");
    let mtext = std::fs::read_to_string(&man).unwrap();
    std::fs::write(&man, mtext.replace("\"step_den\": 30", "\"step_den\": 30 ")).unwrap();
    refused(&d, &["--frames", "0..4"], "manifest_changed");
    std::fs::write(&man, &mtext).unwrap();
    let ev = d.join("events.jsonl");
    let etext = std::fs::read_to_string(&ev).unwrap();
    std::fs::write(&ev, format!("{etext}{{\"f\":149,\"t\":4.966666667,\"ev\":\"marker\",\"name\":\"late\"}}\n")).unwrap();
    refused(&d, &["--frames", "0..4"], "trace_changed");
    std::fs::write(&ev, &etext).unwrap();
    fresh(&d, &["--frames", "0..4"]);
    let no_trace: Value = {
        let mut v: Value = serde_json::from_str(&mtext).unwrap();
        v.as_object_mut().unwrap().remove("events");
        v
    };
    std::fs::write(&man, serde_json::to_string_pretty(&no_trace).unwrap()).unwrap();
    refused(&d, &["--frames", "0..4"], "trace_removed");
    index(&d, &[]);
    fresh(&d, &["--frames", "0..4"]);
    std::fs::write(&man, &mtext).unwrap();
    refused(&d, &["--frames", "0..4"], "trace_added");
    index(&d, &[]);
    // Analysis settings asked at query time.
    refused(&d, &["--frames", "0..4", "--method", "block"], "settings_differ: method");
    refused(&d, &["--frames", "0..4", "--max-side", "640"], "settings_differ: max_side");
    refused(&d, &["--frames", "0..4", "--target", "card"], "settings_differ: targets");
    let r = index(&d, &["--target", "card", "--method", "block"]);
    assert_eq!(r["index"]["status"], json!("built"));
    fresh(&d, &["--frames", "0..4", "--target", "card", "--method", "block"]);
    refused(&d, &["--frames", "0..4", "--method", "flow"], "settings_differ: method");
    // An unchanged source is reused, not rebuilt.
    let r = index(&d, &["--target", "card", "--method", "block"]);
    assert_eq!(r["index"]["status"], json!("fresh"));
    assert_eq!(r["cost"]["decoded_frames"], json!(0));
    // Versions: another algorithm (a valid file), another format (its header).
    let ip = d.join(".retina-motion-index");
    let bytes = std::fs::read(&ip).unwrap();
    let mut ix = retina::motion::index::decode(&bytes).unwrap();
    ix.algorithm = "rm05-activity-0;track-1;cadence-1;align-1".into();
    std::fs::write(&ip, retina::motion::index::encode(&ix).unwrap()).unwrap();
    refused(&d, &["--frames", "0..4"], "algorithm_changed");
    let text = String::from_utf8(bytes.clone()).unwrap().replacen("retina-motion-index/1", "retina-motion-index/2", 1);
    std::fs::write(&ip, text).unwrap();
    refused(&d, &["--frames", "0..4"], "format `retina-motion-index/2`");
    // --reindex rebuilds and reports it.
    let out = d.parent().unwrap().join("reindexed");
    let (code, r) = query(&d, &out, &["--frames", "0..4", "--reindex"]);
    assert_eq!((code, r["index"]["status"].clone()), (0, json!("rebuilt")), "{r}");
    assert_eq!(r["index"]["rebuilt"]["previous"]["status"], json!("incompatible"));
    check(case("repeat-overlap"), &out, &r);
}

/// Criterion 4: the image and byte limits hold on disk, zero writes nothing, an exact budget
/// admits the image that fills it.
#[test]
fn budgets_hold_on_disk_including_zero_tiny_and_exact() {
    let st = set();
    for name in ["quiet-gaps", "bare-vfr-reorder/clip.mp4"] {
        let input = st.dir.join(name);
        let cname = name.split('/').next().unwrap();
        let c = case(cname);
        let probe = out_dir(&format!("budget-probe-{cname}"));
        let (code, r) = query(&input, &probe, &["--max-images", "2", "--max-bytes", "1000000000"]);
        assert_eq!(code, 0, "{r}");
        let sizes: Vec<u64> = {
            let mut ev: Vec<&Value> = r["evidence"].as_array().unwrap().iter().collect();
            ev.sort_by_key(|e| e["rank"].as_u64().unwrap());
            ev.iter().map(|e| e["bytes"].as_u64().unwrap()).collect()
        };
        assert_eq!(sizes.len(), 2);
        for mi in [0u64, 1, 2, 3, 5] {
            for mb in [0u64, 1, sizes[0], sizes[0] + sizes[1], 1_000_000_000] {
                let out = out_dir(&format!("budget-{cname}-{mi}-{mb}"));
                let (code, r) = query(&input, &out, &["--max-images", &mi.to_string(), "--max-bytes", &mb.to_string()]);
                assert_eq!(code, 0, "{mi} {mb}: {r}");
                check(c, &out, &r);
                let (n, b) = (r["budget"]["images"].as_u64().unwrap(), r["budget"]["bytes"].as_u64().unwrap());
                if mi == 0 || mb < 67 {
                    assert_eq!((n, b), (0, 0), "{mi} {mb}");
                }
                if mi >= 1 && mb == sizes[0] {
                    assert_eq!(b, sizes[0], "an exact budget admits the first image: {mi} {mb}");
                }
                if mi >= 2 && mb == sizes[0] + sizes[1] {
                    assert_eq!((n, b), (2, mb), "{mi} {mb}");
                }
                if mi > 0 && mb == 1 {
                    assert_eq!(r["omitted_by_reason"]["max_bytes"].as_u64().unwrap(), r["candidates_total"].as_u64().unwrap());
                }
            }
        }
    }
}

/// Criterion 6: typed run ids stay apart; overlapping runs stay two moments.
#[test]
fn typed_and_overlapping_runs_stay_apart() {
    let st = set();
    let c = case("repeat-overlap");
    let input = st.dir.join("repeat-overlap");
    let mut frames = vec![];
    for inst in ["1", "\"1\""] {
        let out = out_dir(&format!("typed-{}", inst.len()));
        let (code, r) = query(&input, &out, &["--animation", "card.open", "--instance", inst, "--max-images", "4"]);
        assert_eq!(code, 0, "{r}");
        check(c, &out, &r);
        let ms = r["moments"].as_array().unwrap();
        assert_eq!(ms.len(), 1, "{inst}: {ms:?}");
        let want = if inst == "1" { json!(1) } else { json!("1") };
        assert_eq!(ms[0]["key"]["run"], want);
        frames.push((ms[0]["frames"][0].as_u64().unwrap(), ms[0]["frames"][1].as_u64().unwrap()));
    }
    let (a, b) = (frames[0], frames[1]);
    assert!(a.0 <= 10 && 30 < a.1 && a.1 <= 60, "{a:?}");
    assert!(b.0 <= 60 && 80 < b.1 && b.0 > 30, "{b:?}");
    let out = out_dir("overlap");
    let (code, r) = query(&input, &out, &["--animation", "toast.show", "--max-images", "6"]);
    assert_eq!(code, 0, "{r}");
    check(c, &out, &r);
    let keys: Vec<Value> = r["moments"].as_array().unwrap().iter().map(|m| m["key"]["run"].clone()).collect();
    assert_eq!(keys, vec![json!(2), json!("2")]);
    // Both overlap in time; each covers its own run's frames.
    let f: Vec<(u64, u64)> = r["moments"].as_array().unwrap().iter().map(|m| (m["frames"][0].as_u64().unwrap(), m["frames"][1].as_u64().unwrap())).collect();
    assert!(f[0].0 <= 90 && f[0].1 > 120 && f[1].0 <= 100 && f[1].1 > 130 && f[1].0 < f[0].1);
    // An interrupted run and a run without an end say so.
    let out = out_dir("open-run");
    let (code, r) = query(&input, &out, &["--animation", "card.open", "--instance", "5", "--max-images", "2"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!(r["moments"][0]["key"]["status"], json!("incomplete"));
    assert_eq!(r["moments"][0]["frames"][1], json!(150));
    assert!(r["moments"][0]["placement"]["notes"][0].as_str().unwrap().contains("no end"));
}

/// Criterion 7: time queries work without a trace; an action query on a session without one is
/// refused; anchors that cannot place an action leave it unplaced, with nothing attributed.
#[test]
fn no_trace_and_unplaceable_actions() {
    let st = set();
    let out = out_dir("bare-frames");
    let (code, r) = query(&st.dir.join("bare-vfr-reorder/clip.mp4"), &out, &["--frames", "0..12", "--max-images", "12", "--include", "ordered_crops"]);
    assert_eq!(code, 0, "{r}");
    check(case("bare-vfr-reorder"), &out, &r);
    // Display order with reordered storage, a late first picture and variable spacing.
    assert_eq!(r["media"]["first_pts_s"], json!(0.25));
    let o = out_dir("quiet-window");
    let (code, r) = query(&st.dir.join("quiet-gaps"), &o, &["--window", "1.0..2.5", "--max-images", "3"]);
    assert_eq!(code, 0, "{r}");
    check(case("quiet-gaps"), &o, &r);
    let (code, r) = query(&st.dir.join("quiet-gaps"), &out_dir("no-trace-action"), &["--action", "tap-1"]);
    assert_eq!(code, 2, "{r}");
    assert!(r["error"].as_str().unwrap().contains("needs a trace"), "{r}");
    let (code, r) = query(&st.dir.join("bare-vfr-reorder/clip.mp4"), &out_dir("bare-action"), &["--animation", "x"]);
    assert_eq!(code, 2, "{r}");
    for (name, why) in [("anchors-contradictory", "contradict"), ("anchors-one", "one anchor")] {
        let out = out_dir(&format!("unplaced-{name}"));
        let (code, r) = query(&st.dir.join(name), &out, &["--action", "tap-1"]);
        assert_eq!(code, 0, "{r}");
        let m = &r["moments"][0];
        assert_eq!(m["status"], json!("unplaced"), "{m}");
        assert!(m["placement"]["at"]["why"].as_str().unwrap().contains(why), "{m}");
        assert_eq!(r["budget"]["images"], json!(0));
        check(case(name), &out, &r);
    }
}

/// Criterion 8: a transition without alerts gets an image reserved.
#[test]
fn transitions_without_alerts_get_a_reserved_image() {
    let st = set();
    let out = out_dir("reserve");
    let (code, r) = query(&st.dir.join("quiet-gaps"), &out, &["--max-images", "4"]);
    assert_eq!(code, 0, "{r}");
    check(case("quiet-gaps"), &out, &r);
    assert!(r["moments"][0]["coverage"]["transitions"]["without_alerts"].as_u64().unwrap() > 0);
    assert!(r["evidence"].as_array().unwrap().iter().any(|e| e["class"] == "unalerted_transition"), "{}", r["evidence"]);
    assert!(r["budget"]["reserved_for_unalerted_transitions"].as_u64().unwrap() >= 1);
    // And the alerts are shown too.
    assert!(r["evidence"].as_array().unwrap().iter().any(|e| e["class"] == "alert"));
    // Explicit critical windows are protected: chosen before anything else.
    let out = out_dir("critical");
    let (code, r) = query(&st.dir.join("quiet-gaps"), &out, &["--max-images", "3", "--critical", "2.0..2.05"]);
    assert_eq!(code, 0, "{r}");
    check(case("quiet-gaps"), &out, &r);
    let crit: Vec<u64> = r["evidence"].as_array().unwrap().iter().filter(|e| e["class"] == "critical_window").map(|e| e["pos"].as_u64().unwrap()).collect();
    assert_eq!(crit, vec![60, 61]);
}

/// Criterion 9: damaged indexes, a traversing request, an existing output, an index path that is
/// an input, a symbolic link, and a writer holding the lock.
#[test]
fn damaged_indexes_and_unsafe_paths_are_refused() {
    let d = copy_scene("quiet-gaps", "safety");
    index(&d, &[]);
    let ip = d.join(".retina-motion-index");
    let good = std::fs::read(&ip).unwrap();
    let body_at = good.iter().position(|&b| b == b'\n').unwrap() + 1;
    let damaged: Vec<(&str, Vec<u8>, &str)> = vec![
        ("truncated", good[..good.len() / 2].to_vec(), "partial"),
        ("header only", good[..body_at].to_vec(), "partial"),
        (
            "bit flip",
            {
                let mut b = good.clone();
                b[body_at + 40] ^= 0x04;
                b
            },
            "corrupt",
        ),
        ("appended", [good.clone(), b"{}".to_vec()].concat(), "corrupt"),
        ("empty", vec![], "partial"),
        ("binary", vec![0xff; 4096], "corrupt"),
        ("wrong format", String::from_utf8(good.clone()).unwrap().replacen("retina-motion-index/1", "other/1", 1).into_bytes(), "incompatible"),
    ];
    for (what, bytes, status) in damaged {
        std::fs::write(&ip, &bytes).unwrap();
        let out = d.parent().unwrap().join("damaged-out");
        let (code, r) = query(&d, &out, &["--frames", "0..4"]);
        assert_eq!((code, r["index"]["status"].as_str().unwrap()), (4, status), "{what}: {r}");
        assert!(!out.exists());
    }
    // A body whose hash is right but whose references are not.
    let mut ix = retina::motion::index::decode(&good).unwrap();
    ix.transitions.push(retina::motion::index::Transition { first: 170, end: 9000, bbox: [0, 0, 1, 1], peak_px: 2 });
    let body = serde_json::to_vec(&ix).unwrap();
    use sha2::Digest;
    let h = json!({"format": "retina-motion-index/1", "body_bytes": body.len(), "body_sha256": sha2::Sha256::digest(&body).iter().map(|b| format!("{b:02x}")).collect::<String>()});
    std::fs::write(&ip, [serde_json::to_vec(&h).unwrap(), b"\n".to_vec(), body].concat()).unwrap();
    let (code, r) = query(&d, &d.parent().unwrap().join("ref-out"), &["--frames", "0..4"]);
    assert_eq!((code, r["index"]["status"].as_str().unwrap()), (4, "corrupt"), "{r}");
    // A missing index.
    std::fs::remove_file(&ip).unwrap();
    let (code, r) = query(&d, &d.parent().unwrap().join("missing-out"), &["--frames", "0..4"]);
    assert_eq!((code, r["index"]["status"].as_str().unwrap()), (4, "missing"), "{r}");
    std::fs::write(&ip, &good).unwrap();
    // An existing --out is refused and left as it was.
    let out = d.parent().unwrap().join("exists");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("keep.txt"), b"keep").unwrap();
    let (code, _) = query(&d, &out, &["--frames", "0..4"]);
    assert_eq!(code, 2);
    assert_eq!(std::fs::read(out.join("keep.txt")).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
    // An index path that is an input, or a symbolic link, is refused; the input is unchanged.
    let media = std::fs::read(d.join("clip.mp4")).unwrap();
    let o = run(&["motion", "index", s(&d), "--index", s(&d.join("clip.mp4")), "--json"]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(std::fs::read(d.join("clip.mp4")).unwrap(), media);
    let o = run(&["motion", "query", s(&d), "--index", s(&d.join("session.json")), "--out", s(&d.parent().unwrap().join("x")), "--json"]);
    assert_eq!(o.status.code(), Some(2));
    #[cfg(unix)]
    {
        let link = d.parent().unwrap().join("link.index");
        std::os::unix::fs::symlink(d.join("clip.mp4"), &link).unwrap();
        let o = run(&["motion", "index", s(&d), "--index", s(&link), "--json"]);
        assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stdout));
        assert_eq!(std::fs::read(d.join("clip.mp4")).unwrap(), media);
    }
    // A request whose session leaves its directory.
    let rq = d.parent().unwrap().join("req");
    std::fs::create_dir_all(&rq).unwrap();
    std::fs::write(rq.join("r.json"), br#"{"session": "../quiet-gaps", "frames": [0, 4]}"#).unwrap();
    let (code, r) = json_run(&["motion", "query", "--request", s(&rq.join("r.json")), "--out", s(&rq.join("o")), "--json"]);
    assert_eq!(code, 2, "{r}");
    std::fs::write(rq.join("r.json"), br#"{"session": "/etc", "frames": [0, 4]}"#).unwrap();
    let (code, _) = json_run(&["motion", "query", "--request", s(&rq.join("r.json")), "--out", s(&rq.join("o")), "--json"]);
    assert_eq!(code, 2);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&d, rq.join("escape")).unwrap();
        std::fs::write(rq.join("r.json"), br#"{"session": "escape", "frames": [0, 4]}"#).unwrap();
        let (code, r) = json_run(&["motion", "query", "--request", s(&rq.join("r.json")), "--out", s(&rq.join("o")), "--json"]);
        assert_eq!(code, 2, "{r}");
    }
    std::fs::write(rq.join("r.json"), br#"{"session": "x", "expected": [1]}"#).unwrap();
    let (code, r) = json_run(&["motion", "query", "--request", s(&rq.join("r.json")), "--out", s(&rq.join("o")), "--json"]);
    assert_eq!(code, 2, "a label in a request is refused: {r}");
    assert!(!rq.join("o").exists());
    // A writer holding the lock: a second writer fails and the index is unchanged.
    let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(d.join(".retina-motion-index.lock")).unwrap();
    lock.lock().unwrap();
    let o = run(&["motion", "index", s(&d), "--force", "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stdout));
    assert!(String::from_utf8_lossy(&o.stdout).contains("lock"));
    assert_eq!(std::fs::read(&ip).unwrap(), good);
    lock.unlock().unwrap();
    let r = index(&d, &["--force"]);
    assert_eq!(r["index"]["status"], json!("built"));
}

/// A failed publication leaves nothing at --out; the index and the session stay as they were.
#[cfg(unix)]
#[test]
fn a_failed_write_publishes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let d = copy_scene("anchors-one", "write-fail");
    index(&d, &[]);
    let ro = d.parent().unwrap().join("ro");
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(ro.join("probe"), b"x").is_ok() {
        // Running as root: permissions do not stop writes.
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let (code, r) = query(&d, &ro.join("ev"), &["--frames", "0..4"]);
    assert_eq!(code, 1, "{r}");
    assert!(std::fs::read_dir(&ro).unwrap().next().is_none());
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The same query twice gives the same images and report (but for timings); the library and the
/// command line agree; no report or index holds the directories of the inputs.
#[test]
fn queries_are_deterministic_and_keep_paths_private() {
    let st = set();
    let input = st.dir.join("repeat-overlap");
    let mut reps = vec![];
    for i in 0..2 {
        let out = out_dir(&format!("det{i}"));
        let (code, mut r) = query(&input, &out, &["--object", "card", "--max-images", "5"]);
        assert_eq!(code, 0, "{r}");
        let imgs: Vec<Vec<u8>> = r["evidence"].as_array().unwrap().iter().map(|e| std::fs::read(out.join(e["file"].as_str().unwrap())).unwrap()).collect();
        r["cost"] = Value::Null;
        r["output"] = Value::Null;
        r["metadata"] = Value::Null;
        reps.push((r, imgs));
        let meta = std::fs::read_to_string(out.join("evidence.json")).unwrap();
        assert!(!meta.contains(st.dir.to_str().unwrap()), "evidence.json names the input directory");
    }
    assert_eq!(reps[0], reps[1]);
    // The library, in this process.
    let out = out_dir("library");
    let (mut lib, code) = retina::motion::query::query(&retina::motion::query::Opts {
        input: Some(input.clone()),
        object: Some("card".into()),
        max_images: Some(5),
        out: Some(out.clone()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(code, 0);
    lib["cost"] = Value::Null;
    lib["output"] = Value::Null;
    lib["metadata"] = Value::Null;
    assert_eq!(lib["evidence"], reps[0].0["evidence"]);
    assert_eq!(lib["moments"], reps[0].0["moments"]);
    for name in ["portfolio-run-02/.retina-motion-index", "bare-vfr-reorder/clip.mp4.retina-motion-index"] {
        let b = std::fs::read(st.dir.join(name)).unwrap();
        let text = String::from_utf8_lossy(&b);
        assert!(!text.contains(st.dir.to_str().unwrap()), "{name} names the input directory");
    }
}

/// Usage mistakes are exit status 2 with a reason, before any work.
#[test]
fn usage_mistakes_are_refused() {
    let st = set();
    let input = st.dir.join("repeat-overlap");
    let bad: &[&[&str]] = &[
        &["--window", "1..2", "--frames", "0..4"],
        &["--window", "1..2", "--action", "x"],
        &["--instance", "1"],
        &["--occurrence", "2"],
        &["--relative-ms", "-5..5"],
        &["--max-images", "65"],
        &["--include", "everything"],
        &["--window", "3..1"],
        &["--animation", "nope"],
        &["--region", "nowhere"],
        &["--region", "300,170,40,40"],
        &["--critical", "100..101"],
        &["--frames", "140..151"],
    ];
    for a in bad {
        let out = out_dir("usage");
        let (code, r) = query(&input, &out, a);
        assert_eq!(code, 2, "{a:?}: {r}");
        assert_eq!(r["usage"], json!(true), "{a:?}");
        assert!(!out.exists());
    }
    let o = run(&["motion", "query", s(&input), "--json"]);
    assert_eq!(o.status.code(), Some(2), "--out is required");
}

/// A tracker that cannot run (a manifest region too small at the working size) leaves the index
/// built without its events, says so, and a query reports the alert lists as not analysed.
#[test]
fn an_index_without_the_tracker_says_so() {
    let d = copy_scene("quiet-gaps", "no-tracker");
    let man = d.join("session.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&man).unwrap()).unwrap();
    v["regions"] = json!([{"id": "dot", "bbox_px": [150, 40, 8, 8]}]);
    std::fs::write(&man, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let r = index(&d, &["--max-side", "64"]);
    assert_eq!(r["coverage"]["track"]["status"], json!("not_run"), "{r}");
    assert!(r["coverage"]["track"]["why"].as_str().unwrap().contains("motion track could not run"));
    assert_eq!(r["summary"]["regions"][0]["tracked"], json!(false));
    let out = d.parent().unwrap().join("ev");
    let (code, q) = query(&d, &out, &["--max-images", "3"]);
    assert_eq!(code, 0, "{q}");
    assert_eq!(q["moments"][0]["coverage"]["alert_lists"]["track"]["status"], json!("not_analysed"));
    check(case("quiet-gaps"), &out, &q);
    // The same region named on the command line is a usage error.
    let o = run(&["motion", "index", s(&d), "--max-side", "64", "--target", "dot", "--force", "--json"]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stdout));
}
