//! Capture overhead (RM-02): matched instrumented runs of one workload without and with
//! recording, compared on their render telemetry (`retina motion overhead`); and a small, bounded
//! local workload that produces such runs (`retina motion workload`, hidden), so the comparison
//! can be repeated on this machine without recording a desktop.
//!
//! Runs are compared only when they differ by the recording alone: the same mode, clock, build,
//! viewport, animation catalog and run count, a render channel with the same unit, and either
//! durations or frame counts within 20 %. Otherwise the answer is `mismatch`. Too few render rows, an invalid session or a
//! missing render channel give `insufficient_evidence`. A fixed simulation step measures no
//! realtime overhead (`not_applicable`).

use super::session::Mode;
use super::validate::{self, Loaded};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Fewest render intervals per run.
pub const MIN_INTERVALS: usize = 30;
/// Largest relative difference in duration between matched runs.
pub const DURATION_TOLERANCE: f64 = 0.2;

struct Run {
    path: String,
    valid: bool,
    /// The declared target frame rate, num/den.
    target: Option<(u64, u64)>,
    mode: Mode,
    clock: String,
    build: Value,
    viewport: Value,
    catalog: Value,
    runs: usize,
    unit: Option<String>,
    has_media: bool,
    capture_rows: usize,
    capture_values: Vec<f64>,
    capture_unit: Option<String>,
    times: Vec<f64>,
    values: Vec<f64>,
}

fn pct(v: &[f64], p: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    Some(s[((s.len() - 1) as f64 * p).round() as usize])
}

fn read(path: &Path) -> Result<Run> {
    let l: Loaded = validate::load(&validate::Opts { input: path.to_path_buf(), media: None, timeline: false, pinned: None }, true)?;
    let m = &l.manifest;
    let ri = m.roles.iter().position(|r| *r == Some("render_frame"));
    let ci = m.roles.iter().position(|r| *r == Some("capture_frame"));
    let (mut times, mut values, mut capture_rows, mut capture_values) = (vec![], vec![], 0, vec![]);
    for s in l.trace.as_ref().map(|t| t.samples.as_slice()).unwrap_or(&[]) {
        if Some(s.channel as usize) == ri {
            if let Some(t) = s.t.or_else(|| Some(s.f? as f64 * m.step_s()?)) {
                times.push(t);
                if let Some(v) = s.value {
                    values.push(v);
                }
            }
        } else if Some(s.channel as usize) == ci {
            capture_rows += 1;
            if let Some(v) = s.value {
                capture_values.push(v);
            }
        }
    }
    Ok(Run {
        path: path.display().to_string(),
        valid: l.valid,
        mode: m.mode,
        clock: m.clock.name().into(),
        build: m.echo.get("build").cloned().unwrap_or(Value::Null),
        target: m.target_rate,
        viewport: m.echo.get("viewport").cloned().unwrap_or(Value::Null),
        catalog: json!(m.animations),
        runs: l.trace.as_ref().map_or(0, |t| t.runs.len()),
        unit: ri.map(|i| m.units[i].clone()),
        has_media: l.media_path.is_some() || l.sequence.is_some(),
        capture_rows,
        capture_values,
        capture_unit: ci.map(|i| m.units[i].clone()),
        times,
        values,
    })
}

fn stats(r: &Run) -> Value {
    let iv: Vec<f64> = r.times.windows(2).map(|w| (w[1] - w[0]) * 1e3).collect();
    let med = pct(&iv, 0.5);
    let r3 = |x: Option<f64>| x.map(|v| (v * 1e3).round() / 1e3);
    json!({
        "session": r.path,
        "valid": r.valid,
        "render_rows": r.times.len(),
        "capture_rows": r.capture_rows,
        "recorded": r.has_media,
        "duration_s": r.times.first().zip(r.times.last()).map(|(a, b)| r3(Some(b - a))),
        "frame_interval_ms": {"median": r3(med), "p95": r3(pct(&iv, 0.95)), "max": r3(pct(&iv, 1.0))},
        "long_intervals": med.map(|m| iv.iter().filter(|&&d| d >= 2.5 * m).count()),
        "target_rate": r.target.map(|(n, d)| json!({"num": n, "den": d})),
        "render_value": if r.values.is_empty() { Value::Null } else { json!({"unit": r.unit, "median": r3(pct(&r.values, 0.5)), "p95": r3(pct(&r.values, 0.95))}) },
        "capture_value": if r.capture_values.is_empty() { Value::Null } else { json!({"unit": r.capture_unit, "median": r3(pct(&r.capture_values, 0.5)), "p95": r3(pct(&r.capture_values, 0.95))}) },
    })
}

/// Compares runs without recording with runs with recording.
pub fn overhead(without: &[PathBuf], with: &[PathBuf]) -> Result<Value> {
    if without.is_empty() || with.is_empty() {
        bail!(super::validate::UsageError("give at least one --without and one --with session".into()));
    }
    let a: Vec<Run> = without.iter().map(|p| read(p)).collect::<Result<_>>()?;
    let b: Vec<Run> = with.iter().map(|p| read(p)).collect::<Result<_>>()?;
    let all: Vec<&Run> = a.iter().chain(&b).collect();
    let mut mismatch: Vec<String> = vec![];
    let mut insufficient: Vec<String> = vec![];
    let first = all[0];
    for r in &all {
        if !r.valid {
            insufficient.push(format!("{} is not a valid session", r.path));
        }
        // Equal rates, whatever the fraction (60/1 and 120/2).
        if let (Some((a, b)), Some((c, d))) = (r.target, first.target) {
            if a as u128 * d as u128 != c as u128 * b as u128 {
                mismatch.push(format!("target rate differs: {} aims at {a}/{b} fps, {} at {c}/{d} fps", r.path, first.path));
            }
        }
        if r.target.is_none() {
            insufficient.push(format!("{} declares no target_rate: runs aimed at different frame rates cannot be told apart from overhead", r.path));
        }
        if r.unit.is_none() {
            insufficient.push(format!("{} has no render_frame telemetry", r.path));
        } else if r.times.len() < MIN_INTERVALS + 1 {
            insufficient.push(format!("{} has {} render rows (at least {} are needed)", r.path, r.times.len(), MIN_INTERVALS + 1));
        }
        for (what, x, y) in [
            ("mode", json!(r.mode.name()), json!(first.mode.name())),
            ("clock", json!(r.clock), json!(first.clock)),
            ("build", r.build.clone(), first.build.clone()),
            ("viewport", r.viewport.clone(), first.viewport.clone()),
            ("animation catalog", r.catalog.clone(), first.catalog.clone()),
            ("animation runs", json!(r.runs), json!(first.runs)),
            ("render unit", json!(r.unit), json!(first.unit)),
        ] {
            if x != y {
                mismatch.push(format!("{what} differs: {} has {x}, {} has {y}", r.path, first.path));
            }
        }
    }
    for r in &a {
        if r.has_media {
            mismatch.push(format!("{} is in --without but has media: the runs do not differ by recording", r.path));
        }
    }
    for r in &b {
        if !r.has_media && r.capture_rows == 0 {
            mismatch.push(format!("{} is in --with but has neither media nor capture rows", r.path));
        }
    }
    // One workload renders the same frames (recording may slow it down) or runs for the same
    // time (recording may drop frames): a mismatch only when both differ.
    let dur = |r: &Run| r.times.first().zip(r.times.last()).map(|(x, y)| y - x).unwrap_or(0.0);
    let spread = |v: Vec<f64>| {
        let (lo, hi) = v.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), &d| (lo.min(d), hi.max(d)));
        (lo, hi, if hi > 0.0 { (hi - lo) / hi } else { 0.0 })
    };
    let (dmin, dmax, dd) = spread(all.iter().map(|r| dur(r)).collect());
    let (fmin, fmax, df) = spread(all.iter().map(|r| r.times.len() as f64).collect());
    if dd > DURATION_TOLERANCE && df > DURATION_TOLERANCE {
        mismatch.push(format!(
            "render durations ({dmin:.3} to {dmax:.3} s) and frame counts ({fmin} to {fmax}) both differ by more than {:.0} %",
            DURATION_TOLERANCE * 100.0
        ));
    }
    let fixed = all.iter().any(|r| r.mode == Mode::FixedOffscreen);
    let status = if fixed {
        "not_applicable"
    } else if !insufficient.is_empty() {
        "insufficient_evidence"
    } else if !mismatch.is_empty() {
        "mismatch"
    } else {
        "measured"
    };
    let mut v = json!({
        "retina_motion": super::SCHEMA,
        "report": "overhead",
        "report_version": 1,
        "preview": "development preview of Retina Motion RM-02; not part of a release",
        "command": "motion overhead",
        "status": status,
        "without": a.iter().map(stats).collect::<Vec<_>>(),
        "with": b.iter().map(stats).collect::<Vec<_>>(),
        "checks": {"mismatch": mismatch, "insufficient": insufficient, "duration_tolerance": DURATION_TOLERANCE, "min_intervals": MIN_INTERVALS},
        "claims": if fixed { "a fixed simulation step cannot establish realtime overhead" } else { "differences between matched runs; one machine, these runs only" },
    });
    if status == "measured" {
        let pairs = a.len().min(b.len());
        let r3 = |x: f64| (x * 1e3).round() / 1e3;
        let med_iv = |r: &Run| pct(&r.times.windows(2).map(|w| (w[1] - w[0]) * 1e3).collect::<Vec<_>>(), 0.5).unwrap_or(0.0);
        let p95_iv = |r: &Run| pct(&r.times.windows(2).map(|w| (w[1] - w[0]) * 1e3).collect::<Vec<_>>(), 0.95).unwrap_or(0.0);
        let d_med: Vec<f64> = (0..pairs).map(|i| med_iv(&b[i]) - med_iv(&a[i])).collect();
        let d_p95: Vec<f64> = (0..pairs).map(|i| p95_iv(&b[i]) - p95_iv(&a[i])).collect();
        let d_val: Vec<f64> = (0..pairs).filter_map(|i| Some(pct(&b[i].values, 0.5)? - pct(&a[i].values, 0.5)?)).collect();
        let summary = |d: &[f64]| {
            if d.is_empty() {
                return Value::Null;
            }
            json!({
                "median": r3(pct(d, 0.5).unwrap()), "min": r3(pct(d, 0.0).unwrap()), "max": r3(pct(d, 1.0).unwrap()),
                "pairs": d.len(), "same_sign": d.iter().all(|x| *x > 0.0) || d.iter().all(|x| *x < 0.0) || d.iter().all(|x| *x == 0.0),
            })
        };
        v["pairs"] = json!(pairs);
        v["unpaired"] = json!(a.len().max(b.len()) - pairs);
        v["overhead"] = json!({
            "frame_interval_median_ms": summary(&d_med),
            "frame_interval_p95_ms": summary(&d_p95),
            "render_value_median": summary(&d_val),
            "capture_value_median_with": summary(&b.iter().filter_map(|r| pct(&r.capture_values, 0.5)).collect::<Vec<_>>()),
            "note": "with minus without, per pair in the order given; min and max over the pairs bound the estimate; capture_value_median_with is the capture rows' own value (the workload: encode milliseconds per frame) over the recorded runs, not a difference",
        });
    }
    Ok(v)
}

pub fn text(v: &Value) -> String {
    let mut s = format!("overhead: {}\n", v["status"].as_str().unwrap_or("?"));
    for (k, label) in [
        ("frame_interval_median_ms", "frame interval median"),
        ("frame_interval_p95_ms", "frame interval p95"),
        ("render_value_median", "render value median"),
        ("capture_value_median_with", "capture value median (recorded runs)"),
    ] {
        let o = &v["overhead"][k];
        if o.is_object() {
            s += &format!("  {label}: {:+} [{:+}, {:+}] over {} pairs\n", o["median"], o["min"], o["max"], o["pairs"]);
        }
    }
    for k in ["mismatch", "insufficient"] {
        for m in v["checks"][k].as_array().into_iter().flatten() {
            s += &format!("  {k}: {}\n", m.as_str().unwrap_or(""));
        }
    }
    s
}

/// Settings of the local workload.
pub struct WorkloadOpts {
    pub out: PathBuf,
    pub seconds: f64,
    pub fps: u32,
    pub width: usize,
    pub height: usize,
    pub record: bool,
    pub build: String,
}

/// Runs a bounded synthetic render loop on the live monotonic clock: each frame draws a moving
/// scene into memory, logs a render_frame row (value: draw milliseconds), and, with `record`,
/// encodes the frame with Retina's H.264 encoder and logs a capture_frame row. Writes a motion
/// session to `out`. Nothing is shown on screen and nothing outside the process is recorded.
pub fn workload(o: &WorkloadOpts) -> Result<Value> {
    if !(0.5..=30.0).contains(&o.seconds) || !(1..=240).contains(&o.fps) || o.width < 16 || o.height < 16 || o.width > 1920 || o.height > 1080 {
        bail!(super::validate::UsageError("--seconds 0.5..30, --fps 1..240, a size from 16x16 to 1920x1080".into()));
    }
    let dest = Dest::prepare(&o.out)?;
    let r = workload_into(o, &dest);
    if r.is_err() {
        // Only what this run made goes: its own staged and published files are already removed;
        // the directories it created are removed when they are empty.
        dest.remove_created();
    }
    r
}

/// The workload's destination: a new directory, or an existing empty one, opened once. Its
/// files are created and published through that handle, so a directory renamed or replaced by a
/// link during the run is never followed elsewhere.
struct Dest {
    dir: publish::Dir,
    /// Directories this run created, outermost first.
    created: Vec<PathBuf>,
}

impl Dest {
    /// Anything but a new or empty directory is refused before any file is written (exit 2).
    fn prepare(out: &Path) -> Result<Dest> {
        let usage = |m: String| -> anyhow::Error { super::validate::UsageError(m).into() };
        let mut created = vec![];
        match std::fs::symlink_metadata(out) {
            Ok(m) if m.file_type().is_symlink() => return Err(usage(format!("--out {} is a symbolic link: give a new or empty directory", out.display()))),
            Ok(m) if !m.is_dir() => return Err(usage(format!("--out {} exists and is not a directory", out.display()))),
            Ok(_) => {
                if std::fs::read_dir(out)?.next().is_some() {
                    return Err(usage(format!("--out {} is not empty: the workload writes a new session into a new or empty directory", out.display())));
                }
            }
            Err(_) => {
                // Each missing component, outermost first; one that appears meanwhile is not ours.
                let mut missing: Vec<&Path> = out.ancestors().take_while(|a| !a.as_os_str().is_empty() && std::fs::symlink_metadata(a).is_err()).collect();
                missing.reverse();
                for d in missing {
                    match std::fs::create_dir(d) {
                        Ok(()) => created.push(d.to_path_buf()),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && d != out => {}
                        Err(e) => {
                            Dest { dir: publish::Dir::none(), created }.remove_created();
                            bail!("--out {}: {e}", d.display());
                        }
                    }
                }
            }
        }
        match publish::Dir::open(out) {
            Ok(dir) => Ok(Dest { dir, created }),
            Err(e) => {
                Dest { dir: publish::Dir::none(), created }.remove_created();
                Err(usage(format!("--out {}: {e} (give a new or empty directory)", out.display())))
            }
        }
    }

    fn remove_created(&self) {
        for d in self.created.iter().rev() {
            // Fails, and keeps it, when anything is inside.
            let _ = std::fs::remove_dir(d);
        }
    }
}

/// Atomic publication of new files in one directory: each file is written under a hidden name
/// created exclusively, then linked under its final name, which fails when that name exists in
/// any form (a file, a directory, a link). Nothing is ever replaced and no link is followed.
mod publish {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io;
    use std::path::Path;

    /// The file's identity (device, inode): what this run may remove.
    pub type Id = (u64, u64);

    #[cfg(unix)]
    pub struct Dir(Option<std::os::fd::OwnedFd>);

    #[cfg(unix)]
    fn c(name: &std::ffi::OsStr) -> io::Result<std::ffi::CString> {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    #[cfg(unix)]
    impl Dir {
        pub fn none() -> Dir {
            Dir(None)
        }

        /// The directory itself, never through a link at its last component.
        pub fn open(path: &Path) -> io::Result<Dir> {
            use std::os::fd::FromRawFd;
            let p = c(path.as_os_str())?;
            // SAFETY: a valid C string; the descriptor is owned below.
            let fd = unsafe { libc::open(p.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a descriptor just opened and owned by nobody else.
            Ok(Dir(Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })))
        }

        fn fd(&self) -> io::Result<i32> {
            use std::os::fd::AsRawFd;
            self.0.as_ref().map(|f| f.as_raw_fd()).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }

        /// A new hidden file for `name`, created exclusively in this directory.
        pub fn create(&self, name: &str) -> io::Result<(OsString, File, Id)> {
            use std::os::fd::FromRawFd;
            use std::os::unix::fs::MetadataExt;
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            loop {
                let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let tmp = OsString::from(format!(".{name}.retina-{}-{n}", std::process::id()));
                let t = c(&tmp)?;
                // SAFETY: a valid descriptor and C string; the descriptor is owned below.
                let fd = unsafe {
                    libc::openat(
                        self.fd()?,
                        t.as_ptr(),
                        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        0o644 as libc::c_uint,
                    )
                };
                if fd < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(e);
                }
                // SAFETY: a descriptor just opened and owned by nobody else.
                let f = unsafe { File::from_raw_fd(fd) };
                let m = f.metadata()?;
                return Ok((tmp, f, (m.dev(), m.ino())));
            }
        }

        /// Links `tmp` under `name`; fails with AlreadyExists when `name` exists in any form.
        pub fn link_new(&self, tmp: &OsString, name: &str) -> io::Result<()> {
            let (t, n) = (c(tmp)?, c(name.as_ref())?);
            let fd = self.fd()?;
            // SAFETY: valid descriptors and C strings. Flags 0: a link at `tmp` is not followed.
            if unsafe { libc::linkat(fd, t.as_ptr(), fd, n.as_ptr(), 0) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Removes `name` only while it is still the file `id`. Another writer's file that took
        /// the name stays. (The check and the removal are two calls: see the limits in
        /// docs/motion-session.md.)
        pub fn remove_if(&self, name: &std::ffi::OsStr, id: Id) {
            let Ok(n) = c(name) else { return };
            let Ok(fd) = self.fd() else { return };
            // SAFETY: an all-zero stat is valid; fstatat fills it.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: valid descriptor, C string and stat buffer.
            if unsafe { libc::fstatat(fd, n.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 && (st.st_dev as u64, st.st_ino as u64) == id {
                // SAFETY: valid descriptor and C string.
                unsafe { libc::unlinkat(fd, n.as_ptr(), 0) };
            }
        }
    }

    /// Elsewhere: by path, linking without replacing; a published file is left in place on
    /// failure because its identity cannot be checked.
    #[cfg(not(unix))]
    pub struct Dir(Option<std::path::PathBuf>);

    #[cfg(not(unix))]
    impl Dir {
        pub fn none() -> Dir {
            Dir(None)
        }

        pub fn open(path: &Path) -> io::Result<Dir> {
            if std::fs::symlink_metadata(path)?.is_dir() {
                Ok(Dir(Some(path.to_path_buf())))
            } else {
                Err(io::Error::from(io::ErrorKind::NotADirectory))
            }
        }

        fn at(&self, name: &std::ffi::OsStr) -> io::Result<std::path::PathBuf> {
            self.0.as_ref().map(|d| d.join(name)).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }

        pub fn create(&self, name: &str) -> io::Result<(OsString, File, Id)> {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            loop {
                let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let tmp = OsString::from(format!(".{name}.retina-{}-{n}", std::process::id()));
                match std::fs::OpenOptions::new().write(true).create_new(true).open(self.at(&tmp)?) {
                    Ok(f) => return Ok((tmp, f, (0, n))),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
        }

        pub fn link_new(&self, tmp: &OsString, name: &str) -> io::Result<()> {
            std::fs::hard_link(self.at(tmp)?, self.at(name.as_ref())?)
        }

        /// Only the hidden staged names are removed here.
        pub fn remove_if(&self, name: &std::ffi::OsStr, _id: Id) {
            if name.to_string_lossy().starts_with('.') {
                if let Ok(p) = self.at(name) {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
}

/// A test hook (`RETINA_WORKLOAD_GATE=PREFIX`): before publishing NAME, when PREFIX.NAME exists,
/// it is opened and read to its end. A FIFO there holds the run at that point until the test has
/// done what it races against, with no timing involved.
fn gate(name: &str) {
    if let Some(prefix) = std::env::var_os("RETINA_WORKLOAD_GATE") {
        let mut p = prefix;
        p.push(format!(".{name}"));
        if let Ok(mut f) = std::fs::File::open(&p) {
            let _ = std::io::copy(&mut f, &mut std::io::sink());
        }
    }
}

/// Writes every file under a hidden name, then links them under their names in order (the
/// session last). A name that exists by then, made by another writer, fails the run: what this
/// run published is removed again (only while it is still this run's file) and the other
/// writer's file is left as it is.
fn publish_all(dir: &publish::Dir, out: &Path, files: Vec<(&str, Box<dyn FnOnce(&mut std::fs::File) -> Result<()> + '_>)>) -> Result<()> {
    use std::io::Write as _;
    struct Staged<'a> {
        dir: &'a publish::Dir,
        tmp: Vec<(std::ffi::OsString, publish::Id)>,
        published: Vec<(String, publish::Id)>,
        done: bool,
    }
    impl Drop for Staged<'_> {
        fn drop(&mut self) {
            for (t, id) in &self.tmp {
                self.dir.remove_if(t, *id);
            }
            if !self.done {
                for (n, id) in self.published.iter().rev() {
                    self.dir.remove_if(n.as_ref(), *id);
                }
            }
        }
    }
    let mut st = Staged { dir, tmp: vec![], published: vec![], done: false };
    let mut ready = vec![];
    for (name, fill) in files {
        let (tmp, mut f, id) = dir.create(name).map_err(|e| anyhow::anyhow!("{}: {e}", out.join(name).display()))?;
        st.tmp.push((tmp.clone(), id));
        fill(&mut f)?;
        f.flush()?;
        f.sync_all().map_err(|e| anyhow::anyhow!("{}: {e}", out.join(name).display()))?;
        ready.push((name, tmp, id));
    }
    for (name, tmp, id) in ready {
        gate(name);
        match dir.link_new(&tmp, name) {
            Ok(()) => st.published.push((name.to_string(), id)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!("{}: created by another writer during the run; it was left as it is and this run's files were removed", out.join(name).display())
            }
            Err(e) => bail!("{}: {e}", out.join(name).display()),
        }
    }
    st.done = true;
    Ok(())
}

fn workload_into(o: &WorkloadOpts, dest: &Dest) -> Result<Value> {
    use crate::media::encode::{EncodeOpts, H264Writer};
    use crate::util::Rgb;
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};
    let (w, h) = (o.width & !1, o.height & !1);
    let n = (o.seconds * o.fps as f64).round() as usize;
    let mut enc = if o.record { Some(H264Writer::new(w, h, o.fps as f64, &EncodeOpts { qp: 24, keyint: o.fps, screen: false, bt709: false })?) } else { None };
    let mut img = Rgb::new(w, h);
    let mut rows = String::new();
    let start = Instant::now();
    let period = Duration::from_secs_f64(1.0 / o.fps as f64);
    let mut renders: Vec<f64> = Vec::with_capacity(n);
    let _ = writeln!(rows, "{{\"t\":0.0,\"ev\":\"telemetry\",\"channel\":\"intent\",\"value\":1}}");
    let _ = writeln!(rows, "{{\"t\":0.0,\"ev\":\"anim_start\",\"id\":\"scene.move\",\"run\":1}}");
    for i in 0..n {
        let target = start + period * i as u32;
        if let Some(d) = target.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
        let t0 = Instant::now();
        // The scene: a gradient, a moving bar and a moving block, every pixel written.
        let x = (i * 7) % w.max(1);
        for (k, px) in img.data.chunks_exact_mut(3).enumerate() {
            let (px_x, px_y) = (k % w, k / w);
            let g = ((px_x + px_y + i) & 0xff) as u8;
            let bar = px_x.abs_diff(x) < 24;
            let block = px_y.abs_diff((i * 3) % h) < 32 && px_x.abs_diff(w / 2) < 32;
            px.copy_from_slice(&if bar {
                [240, 240, 240]
            } else if block {
                [220, 80, 60]
            } else {
                [g / 2, g / 3, 90]
            });
        }
        let t_render = start.elapsed().as_secs_f64();
        let work = t0.elapsed().as_secs_f64() * 1e3;
        renders.push(t_render);
        let _ = writeln!(rows, "{{\"t\":{t_render:.9},\"ev\":\"telemetry\",\"channel\":\"render\",\"value\":{work:.6}}}");
        if let Some(e) = enc.as_mut() {
            let t1 = Instant::now();
            e.push_rgb(&img)?;
            let t_cap = start.elapsed().as_secs_f64();
            let cost = t1.elapsed().as_secs_f64() * 1e3;
            let _ = writeln!(rows, "{{\"t\":{t_cap:.9},\"ev\":\"telemetry\",\"channel\":\"capture\",\"value\":{cost:.6}}}");
        }
    }
    let end = start.elapsed().as_secs_f64();
    let _ = writeln!(rows, "{{\"t\":{end:.9},\"ev\":\"anim_end\",\"id\":\"scene.move\",\"run\":1,\"interrupted\":false}}");
    let mut m = json!({
        "schema": "motion/0.1",
        "mode": "realtime_device",
        "clock": {"kind": "monotonic", "description": "seconds since the workload started"},
        "events": "events.jsonl",
        "viewport": {"width": w, "height": h},
        "animations": ["scene.move"],
        "telemetry": [
            {"channel": "render", "unit": "ms", "source": "engine", "role": "render_frame", "description": "time to draw the frame"},
            {"channel": "capture", "unit": "ms", "source": "recorder", "role": "capture_frame", "description": "time to encode the frame"},
            {"channel": "intent", "unit": "flag", "source": "engine", "role": "intent_motion"},
        ],
        "capture": {"source": if o.record { "engine_recorder" } else { "unknown" }, "scope": "target_only", "permission": "not_required", "instrumentation": "development_build"},
        "build": o.build,
        "target_rate": {"num": o.fps, "den": 1},
        "description": "retina motion workload: a bounded synthetic render loop",
    });
    // The clip is encoded beside the system's temporary files, then copied into its hidden name.
    let mut files: Vec<(&str, Box<dyn FnOnce(&mut std::fs::File) -> Result<()>>)> = vec![];
    if let Some(e) = enc {
        let spool = crate::ff::stage::Staged::spool("mp4")?;
        e.finish(spool.path(), vec![], &[])?;
        files.push((
            "clip.mp4",
            Box::new(move |f| {
                std::io::copy(&mut std::fs::File::open(spool.path())?, f)?;
                Ok(())
            }),
        ));
        m["media"] = json!("clip.mp4");
        // Frame i is encoded at i / fps: the first and last frames match their render times,
        // within the time it took to draw and encode them (one period at most is claimed).
        let p = 1.0 / o.fps as f64;
        m["anchors"] = json!([
            {"engine_s": renders[0], "media_pts_s": 0.0, "uncertainty_s": p, "reference": "first frame, encoded at 0"},
            {"engine_s": renders[n - 1], "media_pts_s": (n - 1) as f64 * p, "uncertainty_s": p, "reference": "last frame, encoded at its index"},
        ]);
    }
    files.push(("events.jsonl", Box::new(move |f| Ok(std::io::Write::write_all(f, rows.as_bytes())?))));
    let session = serde_json::to_string_pretty(&m)? + "\n";
    files.push(("session.json", Box::new(move |f| Ok(std::io::Write::write_all(f, session.as_bytes())?))));
    publish_all(&dest.dir, &o.out, files)?;
    Ok(json!({"out": o.out, "frames": n, "recorded": o.record, "target_rate": [o.fps, 1], "elapsed_s": (end * 1e3).round() / 1e3}))
}
