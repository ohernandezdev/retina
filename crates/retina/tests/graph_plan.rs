//! Frame-dropping decisions planned through per-frame filters (`scale,drawtext,fps`): the
//! decoder then skips the frames the decision drops. The output must be byte-identical to the
//! unplanned graph (`RETINA_PLAN_THROUGH=0`), and a filter that counts frames must stop it.
//! Also: select's scene score taken beside the decoder equals the score the graph takes.

mod common;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_retina");

fn dir() -> PathBuf {
    common::bounded();
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("retina_graph_plan");
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A 4 s, 25 fps H.264 clip with a key frame every 10 frames (made once).
fn clip() -> PathBuf {
    static ONCE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        let d = dir();
        let p = d.join("clip.mp4");
        let o = Command::new(BIN)
            .current_dir(&d)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=25:duration=4",
                "-c:v",
                "libx264",
                "-g",
                "10",
                "-pix_fmt",
                "yuv420p",
                "clip.mp4",
            ])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        p
    })
    .clone()
}

/// framemd5 of `-vf graph` (and extra output options), and the planner's line at -v verbose.
fn run(graph: &str, extra: &[&str], plan: bool) -> (String, Option<String>) {
    let c = clip();
    let mut args = vec!["-v", "verbose", "-i", c.to_str().unwrap(), "-vf", graph];
    args.extend_from_slice(extra);
    args.extend_from_slice(&["-f", "framemd5", "-"]);
    let o = Command::new(BIN).args(&args).env("RETINA_PLAN_THROUGH", if plan { "1" } else { "0" }).env("RETINA_HWDEC", "off").output().unwrap();
    assert!(o.status.success(), "{graph}: {}", String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr);
    let line = err.lines().find(|l| l.starts_with("[plan]")).map(str::to_string);
    let md5 = String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join("\n");
    (md5, line)
}

#[test]
fn timestamp_decisions_after_per_frame_filters_are_planned_and_change_nothing() {
    // (graph, extra output options, frames decoded when planned)
    let cases: &[(&str, &[&str], &str)] = &[
        // The agents' sheet: scale and a timestamp label, then fps.
        ("scale=160:-2,drawtext=text='%{pts\\:hms}':x=4:y=4:fontsize=16:fontcolor=white:box=1:boxcolor=black,fps=1,tile=2x2", &["-frames:v", "1"], "of 100"),
        ("drawtext=text='%{pts}':fontsize=20,crop=iw/2:ih/2:t*10:0,fps=2", &[], "of 100"),
        // select on n and t after a crop that moves with t, and a drawbox.
        ("crop=200:200:t*20:10,drawbox=x=10:y=10:w=50:h=50:color=red,select='not(mod(n\\,7))'", &[], "15 of 100"),
        ("drawtext=text='%{eif\\:t*25\\:d}':fontsize=20,select='gte(t\\,1.5)*lt(t\\,2.5)'", &[], "25 of 100"),
        ("setsar=1,drawbox=x=0:y=0:w=20:h=20:t=fill,trim=start=1:end=2", &[], "25 of 100"),
    ];
    for (graph, extra, decoded) in cases {
        let (planned, line) = run(graph, extra, true);
        let (plain, _) = run(graph, extra, false);
        assert!(!planned.is_empty(), "{graph}: no frames");
        assert_eq!(planned, plain, "{graph}: planned output differs");
        let line = line.unwrap_or_else(|| panic!("{graph}: not planned"));
        assert!(line.contains(decoded) && !line.contains("100 of 100"), "{graph}: {line}");
    }
}

#[test]
fn a_filter_that_counts_frames_is_not_planned_through() {
    // drawtext's frame number counts the frames it gets: dropping them before it would
    // renumber what it draws. The graph keeps its order, and the reordered graph (what
    // planning through it would amount to) really is different.
    for (graph, reordered) in [
        ("drawtext=text='%{n}':fontsize=40,fps=2", "fps=2,drawtext=text='%{n}':fontsize=40"),
        ("crop=iw/2:ih/2:n:0,fps=2", "fps=2,crop=iw/2:ih/2:n:0"),
        ("drawtext=text='%{e\\:n*2}':fontsize=40,select='not(mod(n\\,10))'", "select='not(mod(n\\,10))',drawtext=text='%{e\\:n*2}':fontsize=40"),
    ] {
        let (planned, line) = run(graph, &[], true);
        let (plain, _) = run(graph, &[], false);
        assert_eq!(line, None, "{graph}: planned through a frame counter");
        assert_eq!(planned, plain, "{graph}");
        let (moved, _) = run(reordered, &[], false);
        assert_eq!(moved.lines().count(), plain.lines().count(), "{reordered}");
        assert_ne!(moved, plain, "{reordered}: reordering should have changed the pictures");
    }
}

#[test]
fn scene_scores_beside_the_decoder_match_the_graphs_own() {
    // select first: scored beside the decoder. After `null`: scored in the graph from the
    // pictures it gets. 8-bit pictures give the same scores either way.
    let c = clip();
    let scores = |graph: &str| {
        let o =
            Command::new(BIN).args(["-v", "error", "-i", c.to_str().unwrap(), "-vf", graph, "-f", "null", "-"]).env("RETINA_HWDEC", "off").output().unwrap();
        assert!(o.status.success(), "{graph}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let print = "metadata=print:key=lavfi.scene_score:file=-";
    let a = scores(&format!("select='gte(scene\\,0)',{print}"));
    let b = scores(&format!("null,select='gte(scene\\,0)',{print}"));
    assert_eq!(a.matches("lavfi.scene_score=").count(), 100, "{a}");
    assert!(a.contains("lavfi.scene_score=0.0") && a.lines().any(|l| l.starts_with("lavfi.scene_score=") && l != "lavfi.scene_score=0.000000"), "{a}");
    assert_eq!(a, b);
    // A threshold selects the same frames either way.
    assert_eq!(scores(&format!("select='gt(scene\\,0.01)',{print}")), scores(&format!("null,select='gt(scene\\,0.01)',{print}")));
}
