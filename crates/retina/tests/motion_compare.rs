//! Retina Motion RM-06: `retina motion review`, `retina motion compare` and the contract, on the
//! synthetic controls (`motion-rm06`), against the acceptance criteria of bench/motion/rm06/README.md.
//! The labels the generator exports (`labels/`) are read here, after the runs; no session references
//! them and no command reads them. Every fixture is generated here.
mod common;
use common::*;
use retina::motion::rm06;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::OnceLock;

/// The generated set, once per test process.
fn set() -> &'static PathBuf {
    static SET: OnceLock<PathBuf> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = tmp("motion_compare", "set").join("rm06");
        let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "1", "--out", s(&dir)]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        dir
    })
}

fn json_run(args: &[&str]) -> (i32, Value) {
    let o = run(args);
    let text = String::from_utf8_lossy(&o.stdout);
    let v = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {text} {}", String::from_utf8_lossy(&o.stderr)));
    (o.status.code().unwrap_or(-1), v)
}

fn rec(name: &str) -> PathBuf {
    set().join("recordings").join(name)
}

#[test]
fn the_set_is_complete_and_labels_stay_apart() {
    let dir = set();
    let pairs: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("pairs.json")).unwrap()).unwrap();
    assert_eq!(pairs["pairs"].as_array().unwrap().len(), 16);
    // The neutral pair list names recordings only: no expectation.
    let text = pairs.to_string();
    for w in ["fixed", "regression", "expected", "outcome", "defect"] {
        assert!(!text.contains(w), "pairs.json mentions `{w}`");
    }
    for (name, _) in rm06::recordings() {
        let (code, r) = json_run(&["motion", "validate", s(&rec(name)), "--json"]);
        assert!(code == 0 && r["valid"] == true, "{name}: {r}");
        // No session file mentions the labels or what a scene contains.
        for f in ["session.json", "events.jsonl"] {
            let t = std::fs::read_to_string(rec(name).join(f)).unwrap();
            assert!(!t.contains("labels") && !t.contains("jump") && !t.contains("defect"), "{name}/{f}");
        }
        assert!(dir.join("labels").join(format!("{name}.json")).is_file());
    }
    assert_eq!(rm06::expected().len(), 16);
    // A second generation to the same path is refused and changes nothing.
    let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "1", "--out", s(dir)]);
    assert_eq!(o.status.code(), Some(2));
    let o = run(&["gen", "--scenario", "motion-rm06", "--seed", "2", "--out", s(&dir.with_extension("x"))]);
    assert_eq!(o.status.code(), Some(2));
}
