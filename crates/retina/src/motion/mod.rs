//! Retina Motion sessions, format `motion/0.1` (development preview, RM-01 of
//! docs/retina-motion.md): read a session manifest, its optional event trace and its media, and
//! say what they establish and what stays unknown.
//!
//! The stages are kept apart. [`timing`] ingests the media's presentation timestamps as the
//! container stores them. [`session`] and [`trace`] read what the capture declared and recorded.
//! [`validate`] puts the facts side by side. Nothing here aligns engine time to media time,
//! measures motion or detects defects: later milestones do. Nothing here downloads, executes or
//! writes anything, and nothing calls FFmpeg.

pub mod fixtures;
pub mod paths;
pub mod session;
pub mod timing;
pub mod trace;
pub mod validate;

use serde::Serialize;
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
            self.errors.push(Issue { code, message: message.into(), file: at.file.clone(), line: at.line, field: at.field.clone() });
        } else {
            self.dropped.entry(code).or_default().0 += 1;
        }
    }
    pub fn warn(&mut self, code: &'static str, message: impl Into<String>, at: &At) {
        self.warning_count += 1;
        if self.warnings.len() < MAX_ISSUES {
            self.warnings.push(Issue { code, message: message.into(), file: at.file.clone(), line: at.line, field: at.field.clone() });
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
