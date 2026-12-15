//! The generated parts of THIRD_PARTY_LICENSES.txt, from the locked dependency sources.
//!
//! - Section 3: every Rust crate compiled into the binary for the four release targets, with its
//!   own licence and notice files in full.
//! - Section 5: the copyright notices inside the C, C++ and assembly files that the native
//!   libraries are built from (`notices/sources.rs` has the inventory), with their terms.
//! - Section 6: the same for the Rust files.
//!
//! The tests fail when the checked-in file differs, when a compiled file states a copyright that
//! the file does not have, and when this build made a native object from a file outside the
//! inventory. Regenerate after a dependency change: `scripts/third_party_licenses.sh` (it sets
//! `RETINA_REGEN_NOTICES=1`). It needs `cargo` and the crates' sources (`cargo fetch --locked`).

#[path = "notices/sources.rs"]
mod sources;

use serde_json::Value;
use sources::{base_of, is_copyright, key, walk, Collected, NATIVE};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const TARGETS: [&str; 4] = ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"];
const RULE: &str = "================================================================================";
const SECTION_3: &str = "3    Other Rust crates compiled into the binary";
const SECTION_4: &str = "4.1  MIT licence";
const SECTION_5: &str = "5    Copyright notices in the native sources";
const SECTION_6: &str = "6    Copyright notices in the Rust sources";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn cargo(args: &[&str]) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let o = Command::new(cargo).current_dir(root()).args(args).output().expect("run cargo");
    assert!(o.status.success(), "cargo {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

/// Text with Unix line ends and no trailing blanks, so that checkouts with CRLF compare equal.
fn norm(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(|l| l.trim_end()).collect();
    lines.join("\n").trim_matches('\n').to_string()
}

/// The licence a choice of `expr` uses: MIT when offered, else the first one listed; for an
/// `AND` expression every conjunct (each chosen the same way).
fn chosen(expr: &str) -> Vec<String> {
    let e = expr.replace('/', " OR ").replace(['(', ')'], " ");
    e.split(" AND ")
        .map(|part| {
            let alts: Vec<&str> = part.split(" OR ").map(str::trim).filter(|a| !a.is_empty()).collect();
            if alts.contains(&"MIT") {
                "MIT".to_string()
            } else {
                alts[0].to_string()
            }
        })
        .collect()
}

/// The token a licence's own file carries in its name (`LICENSE-MIT`, `license-apache-2.0`).
fn file_token(lic: &str) -> &'static str {
    match lic {
        "MIT" => "mit",
        "Apache-2.0" => "apache",
        "Zlib" => "zlib",
        "BSD-2-Clause" | "BSD-3-Clause" => "bsd",
        "0BSD" => "0bsd",
        "Unlicense" => "unlicense",
        "IJG" => "ijg",
        _ => "\u{0}",
    }
}

/// Licences whose text is long and generic (given once in section 4): from their files only
/// the copyright lines are kept.
fn generic(lic: &str) -> bool {
    matches!(lic, "Apache-2.0" | "MPL-2.0" | "CC0-1.0")
}

fn is_licence_name(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    ["licen", "copying", "copyright", "notice", "unlicense"].iter().any(|p| l.starts_with(p))
}

fn copyright_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        // "Copyright 2026 ...", not the licence text's own "copyright notice that ..." lines.
        .filter(|l| {
            (l.starts_with("Copyright") || l.starts_with("COPYRIGHT") || l.starts_with('©'))
                && !l.contains("[yyyy]")
                && !l.contains("{yyyy}")
                && !l.contains("<year>")
        })
        .map(String::from)
        .collect()
}

/// Every file under `dir` (sorted), for `licenses/` directories.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                v.push(p);
            }
        }
    }
    v.sort();
    v
}

/// The notice block of one crate.
fn notices(dir: &Path, expr: &str, authors: &[String]) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).unwrap().flatten().filter_map(|e| e.file_name().to_str().map(String::from)).filter(|n| is_licence_name(n)).collect();
    names.sort();
    let choice = chosen(expr);
    let mut out: Vec<String> = vec![];
    let mut used: BTreeSet<String> = BTreeSet::new();
    let add_file = |out: &mut Vec<String>, label: &str, p: &Path| {
        let text = String::from_utf8_lossy(&std::fs::read(p).unwrap()).to_string();
        out.push(format!("--- {label}"));
        out.extend(norm(&text).lines().map(|l| if l.is_empty() { String::new() } else { format!("    {l}") }));
    };
    for lic in &choice {
        let tok = file_token(lic);
        let own: Vec<&String> =
            names.iter().filter(|n| n.to_ascii_lowercase().contains(tok) && !(tok == "bsd" && n.to_ascii_lowercase().contains("0bsd"))).collect();
        if generic(lic) {
            // Copyright lines of the licence files, the text itself is in section 4.
            let mut lines = vec![];
            for n in &names {
                if n.to_ascii_lowercase().starts_with("notice") {
                    continue;
                }
                if dir.join(n).is_file() {
                    lines.extend(copyright_lines(&String::from_utf8_lossy(&std::fs::read(dir.join(n)).unwrap())));
                }
            }
            lines.dedup();
            out.extend(lines.into_iter().map(|l| format!("    {l}")));
        } else if !own.is_empty() {
            for n in own {
                if used.insert(n.clone()) && dir.join(n).is_file() {
                    add_file(&mut out, n, &dir.join(n));
                }
            }
        } else {
            // A single licence file without the licence's name (LICENSE, LICENSE.md, COPYING).
            for n in &names {
                let l = n.to_ascii_lowercase();
                let named_other = ["mit", "apache", "zlib", "bsd", "unlicense", "whatwg", "notice", "copyright"].iter().any(|t| l.contains(t));
                if !named_other && dir.join(n).is_file() && used.insert(n.clone()) {
                    add_file(&mut out, n, &dir.join(n));
                }
            }
        }
    }
    // Files every choice keeps: NOTICE (Apache-2.0), COPYRIGHT summaries, WHATWG and the
    // licences of code a crate includes from elsewhere (`licenses/`).
    for n in &names {
        let l = n.to_ascii_lowercase();
        if (l.starts_with("notice") || l.starts_with("copyright") || l.contains("whatwg")) && used.insert(n.clone()) {
            let p = dir.join(n);
            if p.is_file() {
                add_file(&mut out, n, &p);
            } else if p.is_dir() {
                for f in files_under(&p) {
                    add_file(&mut out, &f.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"), &f);
                }
            }
        }
        if l == "licenses" && dir.join(n).is_dir() && used.insert(n.clone()) {
            for f in files_under(&dir.join(n)) {
                add_file(&mut out, &f.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"), &f);
            }
        }
    }
    if out.iter().all(|l| !l.to_ascii_lowercase().contains("copyright")) {
        let who = if authors.is_empty() { "the crate's authors".to_string() } else { authors.join(", ") };
        out.insert(0, format!("    Copyright the authors: {who}"));
    }
    out
}

type Packages = BTreeMap<(String, String), (String, PathBuf, Vec<String>)>;

/// name version -> (licence, manifest dir, authors), from the lock file.
fn packages() -> Packages {
    let meta: Value = serde_json::from_str(&cargo(&["metadata", "--locked", "--format-version", "1"])).unwrap();
    let mut pkgs = Packages::new();
    for p in meta["packages"].as_array().unwrap() {
        let name = p["name"].as_str().unwrap().to_string();
        let ver = p["version"].as_str().unwrap().to_string();
        let lic = p["license"].as_str().unwrap_or("NOASSERTION").to_string();
        let dir = Path::new(p["manifest_path"].as_str().unwrap()).parent().unwrap().to_path_buf();
        let authors = p["authors"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        pkgs.insert((name, ver), (lic, dir, authors));
    }
    pkgs
}

/// The crates compiled into the binary for the four release targets.
fn runtime() -> BTreeSet<(String, String)> {
    let mut runtime = BTreeSet::new();
    for t in TARGETS {
        for line in cargo(&["tree", "--locked", "-p", "retina", "--target", t, "-e", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}"]).lines() {
            let mut it = line.split_whitespace();
            if let (Some(n), Some(v)) = (it.next(), it.next()) {
                if n != "retina" {
                    runtime.insert((n.to_string(), v.trim_start_matches('v').to_string()));
                }
            }
        }
    }
    runtime
}

/// Section 3.
fn generate(pkgs: &Packages, runtime: &BTreeSet<(String, String)>) -> String {
    let mut s = String::new();
    s.push_str("Every Rust crate compiled into the binary for the four release targets (from Cargo.lock),\n");
    s.push_str("with its licence (SPDX) and, in full, its own licence and notice files: copyright lines,\n");
    s.push_str("credits, NOTICE files and the licences of code it includes. Where a crate offers a choice,\n");
    s.push_str("retina uses it under MIT, or under the first licence listed when MIT is not offered. For\n");
    s.push_str("Apache-2.0, MPL-2.0 and CC0-1.0 only the copyright lines are repeated here; their texts are\n");
    s.push_str("in section 4 (the BSD-2-Clause text is in section 1.2). Generated by crates/retina/tests/\n");
    s.push_str("notices.rs from the locked sources; the crates of section 1 appear here too.\n");
    for key in runtime {
        let (lic, dir, authors) = pkgs.get(key).unwrap_or_else(|| panic!("{key:?} is not in cargo metadata"));
        let use_as = chosen(lic).join(" AND ");
        s.push_str(&format!("\n{} {}  [{}]  used under {}\n", key.0, key.1, lic, use_as));
        for l in notices(dir, lic, authors) {
            s.push_str(&l);
            s.push('\n');
        }
    }
    s
}

/// The Rust files of a crate that are compiled into the binary (not its tests or examples).
fn rust_files(dir: &Path) -> Vec<String> {
    walk(&dir.join("src"), &["rs"], &["tests", "benches", "examples", "test"])
}

/// Sections 5 (native sources) and 6 (Rust sources).
fn generate_sources(pkgs: &Packages, runtime: &BTreeSet<(String, String)>) -> String {
    let dirs: BTreeMap<String, PathBuf> = pkgs.iter().map(|((n, _), (_, d, _))| (n.clone(), d.clone())).collect();
    let mut s = String::new();
    s.push_str("The projects of section 1 name their authors collectively; their source files also name other\n");
    s.push_str("holders. This section has every distinct copyright line of the C, C++ and assembly files that\n");
    s.push_str("the release builds compile or include, with the terms that follow it in the file and one file\n");
    s.push_str("that carries it. Lines found only in the files of one processor say so. Generated by\n");
    s.push_str("crates/retina/tests/notices.rs from the locked sources.\n");
    for (i, n) in NATIVE.iter().enumerate() {
        let base = base_of(n, &dirs);
        let files = n.files(&base);
        let ver = n.krate.and_then(|k| pkgs.keys().find(|p| p.0 == k)).map(|p| format!(", sources from {} {}", p.0, p.1)).unwrap_or_default();
        s.push_str(&format!("\n5.{}  {}{ver}; {} files, {}\n", i + 1, n.title, files.len(), n.builds));
        let mut c = Collected::default();
        for f in &files {
            c.add(f, &base.join(f), true);
        }
        c.render(&mut s);
    }
    s.push_str(&format!("\n{RULE}\n{SECTION_6}\n{RULE}\n\n"));
    s.push_str("The same for the Rust files of the crates in section 3 and of Retina itself (copies of other\n");
    s.push_str("projects' files): copyright lines inside the files, with the terms that follow them.\n");
    let mut c = Collected::default();
    for k in runtime {
        for f in rust_files(&pkgs[k].1) {
            c.add(&format!("{} {}: src/{f}", k.0, k.1), &pkgs[k].1.join("src").join(&f), false);
        }
    }
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    for f in rust_files(own) {
        c.add(&format!("retina: src/{f}"), &own.join("src").join(&f), false);
    }
    c.render(&mut s);
    s
}

/// Compare `want` with the part of the file between two marks; rewrite it when asked to.
fn check(what: &str, file: &mut String, a: usize, b: usize, want: &str) {
    if norm(&file[a..b]) == norm(want) {
        return;
    }
    if std::env::var_os("RETINA_REGEN_NOTICES").is_some() {
        *file = format!("{}{}\n{}", &file[..a], want, &file[b..]);
        std::fs::write(root().join("THIRD_PARTY_LICENSES.txt"), &*file).unwrap();
        eprintln!("THIRD_PARTY_LICENSES.txt {what} regenerated");
        return;
    }
    let got: Vec<String> = norm(&file[a..b]).lines().map(String::from).collect();
    let exp: Vec<String> = norm(want).lines().map(String::from).collect();
    let first = got.iter().zip(&exp).position(|(g, e)| g != e).unwrap_or(got.len().min(exp.len()));
    panic!(
        "THIRD_PARTY_LICENSES.txt {what} is out of date (first difference at its line {}: file {:?}, expected {:?}); regenerate with RETINA_REGEN_NOTICES=1 cargo test --test notices",
        first + 1,
        got.get(first),
        exp.get(first)
    );
}

#[test]
fn third_party_notices_match_the_locked_sources() {
    let (pkgs, runtime) = (packages(), runtime());
    let mut file = std::fs::read_to_string(root().join("THIRD_PARTY_LICENSES.txt")).unwrap().replace("\r\n", "\n");
    let head = |t: &str| format!("{RULE}\n{t}\n{RULE}\n\n");
    let a = file.find(&head(SECTION_3)).expect("section 3 header") + head(SECTION_3).len();
    let b = a + file[a..].find(&format!("\n{RULE}\n{SECTION_4}")).expect("section 4.1 header");
    check("section 3", &mut file, a, b, &generate(&pkgs, &runtime));
    let a = file.find(&head(SECTION_5)).expect("section 5 header") + head(SECTION_5).len();
    let b = file.len();
    check("sections 5 and 6", &mut file, a, b, &generate_sources(&pkgs, &runtime));
    let v = env!("CARGO_PKG_VERSION");
    assert!(file.contains(&format!("of retina {v},")), "THIRD_PARTY_LICENSES.txt does not name retina {v}");
}

/// Every line of a compiled source file that states a copyright with a year is in the notices,
/// whatever the reader above makes of the file: this looks at lines, not at comments.
#[test]
fn every_copyright_line_of_the_compiled_sources_is_in_the_notices() {
    let (pkgs, runtime) = (packages(), runtime());
    let have = format!(" {} ", key(&std::fs::read_to_string(root().join("THIRD_PARTY_LICENSES.txt")).unwrap()));
    let dirs: BTreeMap<String, PathBuf> = pkgs.iter().map(|((n, _), (_, d, _))| (n.clone(), d.clone())).collect();
    let (mut files, mut missing) = (0, BTreeSet::new());
    let mut look = |label: &str, p: &Path| {
        files += 1;
        for l in String::from_utf8_lossy(&std::fs::read(p).unwrap()).lines() {
            let k = key(l);
            if is_copyright(l)
                && k.split(' ').any(|w| w.len() == 4 && w.parse::<u16>().is_ok_and(|y| (1970..2100).contains(&y)))
                && !have.contains(&format!(" {k} "))
            {
                missing.insert(format!("{label}: {}", l.trim()));
            }
        }
    };
    for n in NATIVE {
        let base = base_of(n, &dirs);
        for f in n.files(&base) {
            look(&format!("{}/{f}", n.base), &base.join(&f));
        }
    }
    for k in &runtime {
        for f in rust_files(&pkgs[k].1) {
            look(&format!("{} {}: src/{f}", k.0, k.1), &pkgs[k].1.join("src").join(&f));
        }
    }
    assert!(files > 2000, "only {files} source files found");
    assert!(
        missing.is_empty(),
        "{} copyright lines are not in THIRD_PARTY_LICENSES.txt:\n{}",
        missing.len(),
        missing.into_iter().collect::<Vec<_>>().join("\n")
    );
}

/// The objects this build made (OpenH264, libopus, libwebp, libvpx, dav1d, rav1d, the vendored
/// decoders and encoder) all come from files of the inventory that the notices are made from.
/// The host's target only; the inventory lists what the other targets compile too.
#[test]
fn native_objects_come_from_inventoried_files() {
    // OUT_DIR is .../build/retina-<hash>/out or .../build/retina/<hash>/out.
    let own = Path::new(env!("OUT_DIR"));
    let build = own.ancestors().find(|d| d.file_name().is_some_and(|n| n == "build")).expect("OUT_DIR has no build directory");
    let dirs: BTreeMap<String, PathBuf> = packages().into_iter().map(|((n, _), (_, d, _))| (n, d)).collect();
    let mut seen = vec![];
    for krate in ["openh264-sys2", "opusic-sys", "libwebp-sys", "rav1d", "retina"] {
        // The newest output of the crate's build script (older versions can be left behind).
        let out = if krate == "retina" {
            own.to_path_buf()
        } else {
            let mut outs: Vec<PathBuf> = vec![];
            for e in std::fs::read_dir(build).unwrap().flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n == krate {
                    outs.extend(std::fs::read_dir(e.path()).unwrap().flatten().map(|d| d.path().join("out")));
                } else if n.strip_prefix(krate).is_some_and(|h| h.starts_with('-')) {
                    outs.push(e.path().join("out"));
                }
            }
            outs.retain(|o| o.is_dir() && objects(o).next().is_some());
            outs.sort_by_key(|o| std::fs::metadata(o).and_then(|m| m.modified()).ok());
            outs.pop().unwrap_or_else(|| panic!("no objects of {krate} under {}", build.display()))
        };
        // File names, without extension, of the inventory of every library this crate builds.
        let libs: Vec<_> = NATIVE
            .iter()
            .filter(|n| if krate == "retina" { n.krate.is_none() || n.krate.is_some_and(|k| k.starts_with("hwcodec")) } else { n.krate == Some(krate) })
            .collect();
        let stem = |f: &str| f.rsplit('/').next().unwrap().split('.').next().unwrap().to_string();
        let mut known: BTreeSet<String> = libs.iter().flat_map(|n| n.files(&base_of(n, &dirs))).map(|f| stem(&f)).collect();
        if krate == "retina" {
            // Retina's own wrappers (MIT) next to the vendored libraries.
            known.extend(walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("third_party"), &["c"], &["libavc", "libhevc"]).iter().map(|f| stem(f)));
            // Written by the builds themselves: libvpx's configuration record.
            known.insert("vpx_config".into());
        }
        let (mut n, mut unknown) = (0, vec![]);
        for o in objects(&out) {
            let name = o.file_stem().unwrap().to_string_lossy().to_string();
            // cc prefixes a hash of the directory: 0123456789abcdef-name.o; dav1d's renamed
            // copies are r<number>.o.
            let name =
                name.split_once('-').filter(|(h, _)| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())).map(|(_, n)| n.to_string()).unwrap_or(name);
            let name = name.split('.').next().unwrap().to_string();
            // The cc crate's compiler probe (Windows), not part of the library.
            if name == "flag_check" {
                continue;
            }
            if krate == "retina" && name.strip_prefix('r').is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            n += 1;
            if !known.contains(&name) {
                unknown.push(o.display().to_string());
            }
        }
        // libvpx's build records every header too.
        for d in dep_files(&out) {
            for w in std::fs::read_to_string(&d).unwrap().replace("\\\n", " ").split_whitespace() {
                let Some((_, rel)) = w.split_once("/upstream/") else { continue };
                let rel = rel.trim_start_matches('/').trim_end_matches(':');
                let vpx = NATIVE.iter().find(|n| n.krate == Some("hwcodec-libvpx-src")).unwrap();
                if w.contains("hwcodec-libvpx-src")
                    && !vpx.only.iter().any(|o| rel.starts_with(&format!("{o}/")) && !rel.split('/').any(|p| vpx.skip.contains(&p)))
                {
                    unknown.push(format!("{}: {rel}", d.display()));
                }
            }
        }
        assert!(unknown.is_empty(), "{krate}: built from files outside the inventory of tests/notices/sources.rs:\n{}", unknown.join("\n"));
        seen.push((krate, n));
    }
    eprintln!("objects checked: {seen:?}");
    for (k, n) in seen {
        // A crate that built almost nothing was not found (rav1d's AArch64 assembly is 19 files).
        assert!(n >= 10, "{k}: only {n} objects found");
    }
}

fn objects(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    // CMake's and configure's own compiler checks are not part of a library.
    files_under(dir).into_iter().filter(|p| {
        p.extension().is_some_and(|x| x == "o" || x == "obj")
            && !p.components().any(|c| ["CMakeScratch", "CompilerIdC", "CompilerIdCXX", "CMakeTmp"].iter().any(|s| c.as_os_str() == *s))
    })
}

fn dep_files(dir: &Path) -> Vec<PathBuf> {
    files_under(dir).into_iter().filter(|p| p.extension().is_some_and(|x| x == "d")).collect()
}
