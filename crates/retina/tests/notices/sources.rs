//! The copyright notices inside source files: the C, C++ and assembly that the native
//! libraries are built from (per release target) and the Rust files of the crates and of
//! Retina itself. The top-level licence of a project names its authors collectively; its files
//! can name others ("Two Orioles, LLC", "Niklas Haas") whose terms ask for the notice in binary
//! distributions, so every distinct copyright line is kept with the terms that follow it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// One native library: where its sources are and which of them can be compiled.
pub struct Native {
    pub title: &'static str,
    /// The crate that carries the sources; None: a directory of this repository.
    pub krate: Option<&'static str>,
    /// Directory of the sources inside the crate, or inside `crates/retina`.
    pub base: &'static str,
    /// Only these directories of `base` (empty: all of it).
    pub only: &'static [&'static str],
    /// Directories never compiled for a release target: other processors, tests, tools.
    /// Anything new in an updated library counts as compiled until it is listed here.
    pub skip: &'static [&'static str],
    pub builds: &'static str,
}

pub const NATIVE: &[Native] = &[
    Native {
        title: "OpenH264",
        krate: Some("openh264-sys2"),
        base: "upstream/codec",
        only: &[],
        skip: &["console", "arm", "mips", "loongarch"],
        builds: "every build (assembly: x86-64 and AArch64)",
    },
    Native {
        title: "libopus",
        krate: Some("opusic-sys"),
        base: "opus",
        only: &["celt", "silk", "src", "include"],
        skip: &["tests", "fixed", "mips"],
        builds: "every build",
    },
    Native { title: "libwebp and libsharpyuv", krate: Some("libwebp-sys"), base: "vendor", only: &["src", "sharpyuv"], skip: &[], builds: "every build" },
    Native {
        title: "libvpx",
        krate: Some("hwcodec-libvpx-src"),
        base: "upstream",
        only: &["vp8", "vp9", "vpx", "vpx_dsp", "vpx_mem", "vpx_ports", "vpx_scale", "vpx_util", "third_party/x86inc"],
        skip: &["mips", "ppc", "loongarch"],
        builds: "Linux and macOS builds",
    },
    Native {
        title: "vp8ft (modified libvpx files, frame-threaded VP8 decoding)",
        krate: None,
        base: "third_party/vp8ft",
        only: &[],
        skip: &[],
        builds: "Linux and macOS builds",
    },
    Native {
        title: "dav1d",
        krate: Some("hwcodec-dav1d-src"),
        base: "upstream",
        only: &["src", "include"],
        skip: &["arm", "loongarch", "ppc", "riscv", "win32", "msvc"],
        builds: "x86-64 Linux build",
    },
    Native { title: "rav1d (assembly)", krate: Some("rav1d"), base: "src", only: &["x86", "ext", "arm"], skip: &["32"], builds: "every build" },
    Native { title: "libavc", krate: None, base: "third_party/libavc", only: &[], skip: &[], builds: "Linux and macOS builds" },
    Native { title: "libhevc", krate: None, base: "third_party/libhevc", only: &[], skip: &[], builds: "Linux and macOS builds" },
    Native { title: "vo-aacenc", krate: None, base: "vendor/vo-aacenc", only: &[], skip: &[], builds: "every build" },
];

const C_EXT: &[&str] = &["c", "cc", "cpp", "cxx", "h", "hpp", "asm", "s", "inc"];

/// Files under `dir` with one of `exts`, as paths relative to `dir` with `/`, sorted.
pub fn walk(dir: &Path, exts: &[&str], skip: &[&str]) -> Vec<String> {
    let mut out = vec![];
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((d, rel)) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap_or_else(|e| panic!("{}: {e}", d.display())).flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if e.path().is_dir() {
                if !skip.contains(&name.as_str()) {
                    stack.push((e.path(), r));
                }
            } else if name.rsplit_once('.').is_some_and(|(_, x)| exts.contains(&x.to_ascii_lowercase().as_str())) {
                out.push(r);
            }
        }
    }
    out.sort();
    out
}

impl Native {
    /// The sources that a release target compiles or includes, relative to `base`.
    pub fn files(&self, base: &Path) -> Vec<String> {
        if self.only.is_empty() {
            return walk(base, C_EXT, self.skip);
        }
        self.only.iter().flat_map(|d| walk(&base.join(d), C_EXT, self.skip).into_iter().map(move |f| format!("{d}/{f}"))).collect()
    }
}

/// The processor a file is for, from its directory.
fn arch(path: &str) -> &'static str {
    let mut v = "";
    for part in path.split('/') {
        match part {
            "x86" | "x86inc" => v = "x86-64",
            "arm" | "arm64" | "armv8" | "64" => v = "AArch64",
            _ => {}
        }
    }
    v
}

/// A copyright notice found in a file: its copyright lines and the terms after them.
#[derive(Clone)]
pub struct Notice {
    pub copyright: Vec<String>,
    /// Empty when the file states none.
    pub terms: Vec<String>,
}

/// Whether a line states a copyright (not "the above copyright notice", not "(c)" in a list).
pub fn is_copyright(l: &str) -> bool {
    let low = l.to_lowercase();
    let year = {
        let b = low.as_bytes();
        b.windows(4).any(|w| (w.starts_with(b"19") || w.starts_with(b"20")) && w[2..].iter().all(u8::is_ascii_digit))
    };
    let mark = low.contains('©') || low.contains("(c)") || low.contains('ⓒ');
    (low.contains("copyright") && (year || mark)) || (mark && year)
}

/// How a licence text starts and how it ends (matched without case, over line ends).
const TERMS: &[(&str, &[&str])] = &[
    ("redistribution and use in source", &["possibility of such damage."]),
    ("permission to use, copy, modify, and", &["performance of this software.", "this notice is preserved."]),
    ("permission to use, copy, modify, distribute and sell", &["without express or implied warranty."]),
    ("permission is hereby granted, free of charge", &["dealings in the software."]),
    ("any party obtaining a copy of these files from the author", &["copyright notice remain intact."]),
    ("conditions of distribution and use: in plain english", &["independent jpeg group's software\"."]),
    ("this software is free software; you can redistribute it or modify it under terms of the mit", &["zlib license"]),
    ("licensed under the 2-clause bsd license", &["except according to those terms."]),
    ("spdx-license-identifier:", &["for more information."]),
    ("licensed under the apache license, version 2.0 (the", &["limitations under the license."]),
    ("licensed under the apache license, version 2.0 <", &["except according to those terms."]),
    ("licensed under the apache license", &["except according to those terms.", "in this directory."]),
    ("use of this source code is governed", &["authors file in the root of the source tree.", "license file."]),
    ("licensed under a bsd-style license", &["except according to those terms.", "license file."]),
    ("this source code form is subject to the terms of the mozilla public", &["mozilla.org/mpl/2.0/."]),
    ("this software is provided 'as-is'", &["from any source distribution."]),
];

/// A comment line without its markers.
fn strip(l: &str) -> String {
    let t = l.trim().trim_start_matches(['/', '*', ';', '!', '+', '|', '\u{feff}', ' ', '\t']);
    let t = t.trim_end_matches(['/', '*', ' ', '\t']);
    let t = t.strip_prefix("#  ").or_else(|| t.strip_prefix("# ")).unwrap_or(t);
    t.trim_end().replace('\u{fffd}', "*")
}

/// The start of a Rust doc comment's text after a header ("# Examples"), where a notice ends.
fn is_code_doc(l: &str) -> bool {
    l.starts_with("# ") || l.starts_with("@file") || l.starts_with("\\file")
}

/// Every notice of one source file.
pub fn notices_of(text: &str, asm: bool) -> Vec<Notice> {
    // Runs of comment lines (blank lines between them included), without their markers.
    let mut runs: Vec<Vec<String>> = vec![vec![]];
    let mut block = false;
    for raw in text.lines() {
        let t = raw.trim().trim_start_matches('\u{feff}');
        let comment = block || t.starts_with("//") || t.starts_with("/*") || (asm && [';', '#', '@'].iter().any(|c| t.starts_with(*c)));
        if t.is_empty() || comment {
            let keep = if comment { strip(t) } else { String::new() };
            runs.last_mut().unwrap().push(keep);
        } else if !runs.last().unwrap().is_empty() {
            runs.push(vec![]);
        }
        // `/* ... */` state after this line.
        let mut s = t;
        loop {
            if block {
                match s.find("*/") {
                    Some(i) => (block, s) = (false, &s[i + 2..]),
                    None => break,
                }
            } else {
                match (s.find("/*"), s.find("//")) {
                    (Some(i), j) if j.is_none_or(|j| i < j) => (block, s) = (true, &s[i + 2..]),
                    _ => break,
                }
            }
        }
    }
    let mut out = vec![];
    for run in runs {
        // The run as one lower-case line, with the line each byte comes from.
        let (mut flat, mut at) = (String::new(), vec![]);
        for (i, l) in run.iter().enumerate() {
            for w in l.to_lowercase().split_whitespace() {
                flat.push_str(w);
                flat.push(' ');
                at.resize(flat.len(), i);
            }
        }
        let mut i = 0;
        while i < run.len() {
            if !is_copyright(&run[i]) {
                i += 1;
                continue;
            }
            let from = at.iter().position(|l| *l >= i).unwrap();
            // The first licence text after the copyright line, and where it ends.
            let terms = TERMS
                .iter()
                .filter_map(|(start, ends)| {
                    let s = from + flat[from..].find(start)?;
                    let e = ends.iter().filter_map(|e| flat[s..].find(e).map(|p| s + p + e.len() - 1)).min()?;
                    Some((s, at[s], at[e]))
                })
                .min_by_key(|t| t.0);
            // A copyright followed by another paragraph and far-away terms has none of its own.
            let (until, terms_at) = match terms {
                Some((_, s, e)) if s <= i + 40 => (s, Some((s, e))),
                _ => (run.len(), None),
            };
            let mut copyright = vec![];
            let mut j = i;
            while j < until.max(i + 1) {
                let l = run[j].trim();
                let low = l.to_lowercase();
                // A holder's name goes on ("Copyright (c) 1994" / "Hewlett-Packard Company").
                let goes_on = j > i && !run[j - 1].is_empty() && copyright.last().is_some_and(|c: &String| c.len() < 70 && is_copyright(c)) && {
                    let prev = copyright.last().unwrap();
                    prev.ends_with(',')
                        || prev.chars().last().is_some_and(|c| c.is_ascii_digit())
                        || prev.ends_with(" and")
                        || prev.ends_with("See the COPYRIGHT")
                };
                if is_copyright(l) || ["written by", "author:", "authors:", "author(s):"].iter().any(|p| low.starts_with(p)) {
                    copyright.push(l.to_string());
                } else if goes_on {
                    let p = copyright.last_mut().unwrap();
                    p.push(' ');
                    p.push_str(l);
                } else if terms_at.is_none() && l.is_empty() {
                    break;
                }
                j += 1;
            }
            let terms = match terms_at {
                Some((s, e)) => {
                    i = e + 1;
                    run[s..=e].to_vec()
                }
                None => {
                    // Terms this reader does not know: the rest of the comment, as it is.
                    let rest = run[i..].iter().take_while(|l| !is_code_doc(l)).take(60).cloned().collect::<Vec<_>>();
                    let low = rest.join(" ").to_lowercase();
                    i = j.max(i + 1);
                    if ["permission", "redistribut", "warrant", "granted"].iter().any(|w| low.contains(w)) {
                        rest
                    } else {
                        vec![]
                    }
                }
            };
            out.push(Notice { copyright, terms });
        }
    }
    out
}

/// Letters and digits only, for comparing notices whatever their layout.
pub fn key(s: &str) -> String {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Notices collected from many files, grouped by terms.
#[derive(Default)]
pub struct Collected {
    /// terms key -> (terms, copyright key -> (line, example file, processors))
    groups: BTreeMap<String, (Vec<String>, BTreeMap<String, (String, String, BTreeSet<&'static str>)>)>,
}

impl Collected {
    pub fn add(&mut self, label: &str, path: &Path, with_arch: bool) {
        let text = String::from_utf8_lossy(&std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).to_string();
        let asm = path.extension().is_some_and(|x| ["asm", "s", "inc"].contains(&x.to_string_lossy().to_ascii_lowercase().as_str()));
        for n in notices_of(&text, asm) {
            let g = self.groups.entry(key(&n.terms.join(" "))).or_insert_with(|| (n.terms.clone(), BTreeMap::new()));
            for c in n.copyright {
                let line = c.split_whitespace().collect::<Vec<_>>().join(" ");
                let e = g.1.entry(key(&line)).or_insert_with(|| (line, label.to_string(), BTreeSet::new()));
                e.2.insert(if with_arch { arch(label) } else { "" });
            }
        }
    }

    pub fn render(&self, out: &mut String) {
        for (terms, lines) in self.groups.values() {
            out.push('\n');
            for (line, example, archs) in lines.values() {
                // Only in the files of one processor.
                let only = if archs.len() == 1 && !archs.contains("") { format!(", {} builds", archs.first().unwrap()) } else { String::new() };
                out.push_str(&format!("  {line}  [{example}{only}]\n"));
            }
            if terms.is_empty() {
                out.push_str("    (no terms in the file: the licence of its project or crate applies, sections 1 and 3)\n");
                continue;
            }
            let indent = terms.iter().filter(|l| !l.is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
            for l in terms {
                out.push_str(&if l.trim().is_empty() { "\n".to_string() } else { format!("    {}\n", &l[indent..]) });
            }
        }
    }
}

/// Where a component's sources are.
pub fn base_of(n: &Native, dirs: &BTreeMap<String, PathBuf>) -> PathBuf {
    match n.krate {
        Some(k) => dirs.get(k).unwrap_or_else(|| panic!("{k} is not in cargo metadata")).join(n.base),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join(n.base),
    }
}
