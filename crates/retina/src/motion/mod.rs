//! Retina Motion sessions, format `motion/0.1` (development preview, RM-01 of
//! docs/retina-motion.md): read a session manifest, its optional event trace and its media, and
//! say what they establish and what stays unknown.
//!
//! The stages are kept apart. [`timing`] ingests the media's presentation timestamps as the
//! container stores them. [`session`] and [`trace`] read what the capture declared and recorded.
//! [`validate`] puts the facts side by side. [`cadence`] (RM-02) measures timing and recording
//! quality; [`regions`] (RM-03) measures global and regional motion from pixels with the
//! trackers of [`estimate`]; [`track`] (RM-04) follows regions through the frames and lists
//! candidate discontinuities; [`index`] (RM-05) keeps what those stages found in a local,
//! versioned index, and [`query`] chooses evidence from it within an image and byte budget.
//! Nothing here downloads or executes anything, and nothing calls FFmpeg.

pub mod align;
pub mod cadence;
pub mod compare;
pub mod estimate;
pub mod fixtures;
pub mod index;
pub mod overhead;
pub mod paths;
pub mod pin;
pub mod query;
pub mod regions;
pub mod rm02;
pub mod rm03;
pub mod rm04;
pub mod rm05;
pub mod rm06;
pub mod session;
pub mod timing;
pub mod trace;
pub mod track;
pub mod validate;

use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// The format version this build reads.
pub const SCHEMA: &str = "motion/0.1";

/// Most issues listed per list; the rest are counted by code.
pub const MAX_ISSUES: usize = 200;

/// Keys that carry evaluation labels (expected defects, injected faults, ground truth). Labels
/// stay in their own files, read by tests and benchmarks only: a runtime manifest or trace that
/// carries one is refused, so that a detector can never read the answer.
pub const LABEL_KEYS: [&str; 12] = [
    "label",
    "labels",
    "expected",
    "expectation",
    "expectations",
    "expected_defects",
    "ground_truth",
    "fault",
    "faults",
    "injected",
    "injected_faults",
    "defect",
];

/// One finding about the input: a stable code, a sentence, and where.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Issue {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

/// Errors make a session invalid; warnings do not.
#[derive(Debug, Default)]
pub struct Issues {
    pub errors: Vec<Issue>,
    pub warnings: Vec<Issue>,
    /// Issues past [`MAX_ISSUES`], by code: (errors, warnings).
    pub dropped: BTreeMap<&'static str, (u64, u64)>,
    /// Every error and warning seen, listed or not.
    pub error_count: u64,
    pub warning_count: u64,
}

/// Where an issue is: file, line, field.
#[derive(Debug, Clone, Default)]
pub struct At {
    pub file: Option<String>,
    pub line: Option<u64>,
    pub field: Option<String>,
}

impl At {
    pub fn file(f: &str) -> At {
        At { file: Some(f.to_string()), ..Default::default() }
    }
    pub fn field(mut self, f: &str) -> At {
        self.field = Some(f.to_string());
        self
    }
    pub fn line(mut self, l: u64) -> At {
        self.line = Some(l);
        self
    }
}

impl Issues {
    pub fn error(&mut self, code: &'static str, message: impl Into<String>, at: &At) {
        self.error_count += 1;
        if self.errors.len() < MAX_ISSUES {
            self.errors.push(Issue {
                code,
                message: clip(&message.into(), MAX_MESSAGE),
                file: at.file.clone(),
                line: at.line,
                field: at.field.as_deref().map(|f| clip(f, MAX_FIELD)),
            });
        } else {
            self.dropped.entry(code).or_default().0 += 1;
        }
    }
    pub fn warn(&mut self, code: &'static str, message: impl Into<String>, at: &At) {
        self.warning_count += 1;
        if self.warnings.len() < MAX_ISSUES {
            self.warnings.push(Issue {
                code,
                message: clip(&message.into(), MAX_MESSAGE),
                file: at.file.clone(),
                line: at.line,
                field: at.field.as_deref().map(|f| clip(f, MAX_FIELD)),
            });
        } else {
            self.dropped.entry(code).or_default().1 += 1;
        }
    }
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }
}

/// Seconds rounded to the nanosecond for printing (the integer timestamps stay exact).
pub fn r9(x: f64) -> f64 {
    (x * 1e9).round() / 1e9
}

/// Longest message and field path kept in an issue, bytes (input text quoted in a message is
/// clipped, so a report never grows with the length of a key or a value).
pub const MAX_MESSAGE: usize = 512;
pub const MAX_FIELD: usize = 160;
/// Longest key or value quoted inside a message, bytes.
pub const MAX_QUOTE: usize = 64;

/// `s` cut to at most `max` bytes on a character boundary, with `…` when cut.
pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// A key or a string from the input, clipped for a message.
pub fn quote(s: &str) -> String {
    clip(s, MAX_QUOTE)
}

/// A JSON value for a message: scalars as written (clipped); arrays and objects by kind only, so
/// that nothing nested is ever copied into a report.
pub fn describe(v: &Value) -> String {
    match v {
        Value::Array(_) => "an array".into(),
        Value::Object(_) => "an object".into(),
        _ => clip(&v.to_string(), MAX_QUOTE),
    }
}

/// Where label keys are, at any depth: paths such as `build.expected` or `regions[0].label`.
/// The values under a label key are never read. At most `limit` paths are returned; the count
/// has them all.
pub fn label_paths(v: &Value, limit: usize) -> (Vec<String>, u64) {
    fn walk(v: &Value, path: &mut String, out: &mut Vec<String>, count: &mut u64, limit: usize) {
        match v {
            Value::Object(o) => {
                for (k, x) in o {
                    let len = path.len();
                    if !path.is_empty() {
                        path.push('.');
                    }
                    path.push_str(&quote(k));
                    if LABEL_KEYS.contains(&k.as_str()) {
                        *count += 1;
                        if out.len() < limit {
                            out.push(clip(path, MAX_FIELD));
                        }
                    } else {
                        walk(x, path, out, count, limit);
                    }
                    path.truncate(len);
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    let len = path.len();
                    path.push_str(&format!("[{i}]"));
                    walk(x, path, out, count, limit);
                    path.truncate(len);
                }
            }
            _ => {}
        }
    }
    let (mut out, mut count) = (vec![], 0);
    walk(v, &mut String::new(), &mut out, &mut count, limit);
    (out, count)
}

/// A copy of `v` without label keys (and what they hold), at any depth.
pub fn strip_labels(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().filter(|(k, _)| !LABEL_KEYS.contains(&k.as_str())).map(|(k, x)| (k.clone(), strip_labels(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(strip_labels).collect()),
        _ => v.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels_are_found_and_removed_at_any_depth() {
        let v = json!({"build": {"meta": [{"x": 1}, {"expected": {"deep": "SENTINEL"}}]}, "labels": 1, "a": {"b": {"ground_truth": "SENTINEL"}}});
        let (paths, n) = label_paths(&v, 10);
        assert_eq!(n, 3);
        assert_eq!(paths, ["a.b.ground_truth", "build.meta[1].expected", "labels"]);
        let s = strip_labels(&v);
        assert!(!s.to_string().contains("SENTINEL"));
        assert_eq!(label_paths(&s, 10).1, 0);
        assert_eq!(s["build"]["meta"][0]["x"], json!(1));
        assert_eq!(clip("ab\u{e9}cd", 3), "ab…");
        assert_eq!(describe(&json!({"expected": "SENTINEL"})), "an object");
    }
}
