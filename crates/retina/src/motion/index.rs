//! `retina motion index` (RM-05): analyse a session, or a video on its own, once, and keep what
//! the analysis found in a versioned local file that later queries read instead of decoding the
//! video again.
//!
//! The index holds facts measured by the earlier stages, never new interpretations:
//!
//! - the presentation timeline as stored (ticks in the media's time base, display order, key
//!   pictures), from [`super::timing`];
//! - per-frame activity: how many pixels of a small luma picture changed since the previous
//!   presented frame, and where; maximal runs of changing frames are *transitions*;
//! - alerts: the events of [`super::track`] (cuts, flashes, jumps, missing layers, timing gaps,
//!   undetermined entries) and the timing gaps and attributed holds of [`super::cadence`], each
//!   with its frames `[first, end)` and box;
//! - the regions it followed and their observed boxes;
//! - the trace's actions (markers and inputs) and animation runs with their typed run ids, each
//!   placed on the media timeline only through two or more consistent anchors
//!   ([`super::align`]), inside their span, with bounds; otherwise `unplaced`, with the reason.
//!
//! Lists the earlier stages cut (1,000 events, 2,000 observations per region) or frames they did
//! not analyse are recorded as such (`coverage`), never as "nothing found".
//!
//! The file is one JSON header line (format, body length, body SHA-256) and the body. It is
//! written to a new temporary file beside it and renamed over the old one, under an exclusive
//! lock (`INDEX.lock`), so a reader sees the old index or the new one, never a part. A reader
//! checks the length, the hash, every field and every reference before using it, and compares
//! the source files' SHA-256, the analysis settings and the format and algorithm versions with
//! the current ones: any difference makes the index stale.

use super::align::{self, Alignment, Anchor};
use super::estimate::Method;
use super::session::{self, Manifest};
use super::validate::{self, UsageError, MANIFEST};
use super::{paths, regions, trace, track, SCHEMA};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The file format this build writes and reads.
pub const FORMAT: &str = "retina-motion-index/1";
/// The analysis this build runs: its activity measure, and the versions of the stages it reads.
pub const ALGORITHM: &str = "rm05-activity-2;track-1;cadence-1;align-1";
/// Largest index read, bytes.
pub const MAX_INDEX_BYTES: u64 = 256 << 20;
/// Longest header line, bytes.
const MAX_HEADER: usize = 1024;
/// Most presented frames an index holds.
pub const MAX_FRAMES: usize = 1_000_000;
/// Most entries of each list (alerts, transitions, actions, runs, observations per region).
pub const MAX_LIST: usize = 100_000;
/// Longest name kept (region ids, animation names, classes), bytes.
pub const MAX_NAME: usize = 256;
/// The name of the default index beside a session's manifest.
pub const DEFAULT_NAME: &str = ".retina-motion-index";
/// Activity: the small picture's longer side, the luma step that counts a pixel as changed,
/// the changed pixels that make a frame change, and the quiet frames a transition may span.
pub const ACTIVITY_SIDE: usize = 160;
pub const ACTIVITY_DELTA: u8 = 8;
pub const ACTIVITY_MIN_PX: u32 = 2;
pub const ACTIVITY_MERGE: usize = 2;
/// The region id `motion track` gets when nothing names a region: only its global events are kept.
pub const PICTURE_REGION: &str = "_picture";
/// Classes of `motion track` that describe and do not warn (not counted as alerts).
const INFO_CLASSES: [&str; 3] = ["fade", "partial_blend", "occlusion"];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileFp {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// `session` or `bare_video`.
    pub kind: String,
    /// Where the media came from: `manifest`, `cli` (`--media`) or `input`.
    pub media_origin: String,
    /// The media's file name only (no directory).
    pub media_name: String,
    pub media: FileFp,
    pub manifest: Option<FileFp>,
    pub trace: Option<FileFp>,
}

/// Analysis settings: changing any of them makes the index stale.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub method: String,
    pub max_side: usize,
    /// Regions given to the tracker, as given (`--target`), or `[]` for the manifest's regions.
    pub targets: Vec<String>,
    pub activity_side: usize,
    pub activity_delta: u8,
    pub activity_min_px: u32,
    pub activity_merge: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Media {
    pub container: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// Seconds per tick: num / den.
    pub time_base: [u64; 2],
    /// Presentation timestamps in display order, ticks (edit list applied).
    pub pts: Vec<i64>,
    /// Duration of the last frame, ticks.
    pub last_dur: i64,
    /// Display positions of key pictures.
    pub keys: Vec<usize>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    /// The small picture's size.
    pub size: [usize; 2],
    /// Per frame: pixels of the small picture that changed since the previous frame (0 for the first).
    pub changed: Vec<u32>,
    /// Per frame: the box of the changed pixels in media pixels, `[x, y, w, h]`.
    pub bbox: Vec<Option<[u32; 4]>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub first: usize,
    pub end: usize,
    pub bbox: [u32; 4],
    pub peak_px: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Alert {
    pub id: usize,
    /// `track` or `cadence`.
    pub source: String,
    pub class: String,
    pub status: String,
    /// Whether it warns (false: a description, such as an occlusion or a fade).
    pub alert: bool,
    pub scope: String,
    pub region: Option<String>,
    pub first: usize,
    pub end: usize,
    pub bbox: Option<[f64; 4]>,
    pub note: Option<String>,
}

/// What a stage analysed and listed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Analysed {
    /// `complete`, `partial` or `not_run`.
    pub status: String,
    /// The frames analysed, `[first, end)`.
    pub frames: [usize; 2],
    /// Entries are complete for frames before this one.
    pub complete_until: usize,
    pub listed: u64,
    pub total: u64,
    pub why: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Coverage {
    pub activity: Analysed,
    pub track: Analysed,
    pub cadence: Analysed,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Obs {
    pub pos: usize,
    pub state: String,
    pub bbox: [f64; 4],
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RegionIx {
    pub id: String,
    /// `manifest` or `cli`.
    pub source: String,
    /// The box at the first frame, media pixels.
    pub bbox: [f64; 4],
    pub target: Option<String>,
    pub tracked: bool,
    pub why_not_tracked: Option<String>,
    pub obs: Vec<Obs>,
    /// Observations are listed for frames before this one.
    pub obs_until: usize,
}

/// Media seconds of an engine time: (estimate, low, high), or why not.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub engine_s: Option<f64>,
    pub media_s: Option<[f64; 3]>,
    pub why: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ActionIx {
    /// `marker` or `input`.
    pub kind: String,
    /// A marker's name, an input's target; `None` for an input without one.
    pub name: Option<String>,
    /// 1 for the first action of this kind and name in the trace, 2 for the next...
    pub occurrence: usize,
    pub line: u64,
    pub at: Place,
    /// For an input: its release, when the trace has one.
    pub release: Option<Place>,
    pub release_kind: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RunIx {
    pub animation: String,
    /// The run id as written: a number, a string or null. `1` and `"1"` are different runs.
    pub run: Value,
    pub line: u64,
    pub status: String,
    pub target: Option<String>,
    pub start: Option<Place>,
    pub end: Option<Place>,
    pub overlapped: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TraceIx {
    pub complete: bool,
    /// `aligned`, `offset_only`, `unknown` or `contradictory`.
    pub alignment: String,
    pub alignment_why: Option<String>,
    pub engine_span_s: Option<[f64; 2]>,
    pub actions: Vec<ActionIx>,
    pub actions_total: usize,
    pub runs: Vec<RunIx>,
    pub runs_total: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub first: usize,
    pub end: usize,
    pub pause: bool,
    pub cause: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub format: String,
    pub algorithm: String,
    pub retina: String,
    pub source: Source,
    pub settings: Settings,
    /// motion/0.1 mode, or `bare`.
    pub mode: String,
    pub media: Media,
    pub activity: Activity,
    pub transitions: Vec<Transition>,
    pub alerts: Vec<Alert>,
    pub holds: Vec<Hold>,
    pub coverage: Coverage,
    pub regions: Vec<RegionIx>,
    pub trace: Option<TraceIx>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    format: String,
    body_bytes: u64,
    body_sha256: String,
}

impl Index {
    pub fn frames(&self) -> usize {
        self.media.pts.len()
    }
    pub fn tick_s(&self) -> f64 {
        self.media.time_base[0] as f64 / self.media.time_base[1] as f64
    }
    pub fn pts_s(&self, k: usize) -> f64 {
        self.media.pts[k] as f64 * self.tick_s()
    }
    /// The end of the presentation, seconds.
    pub fn end_s(&self) -> f64 {
        let n = self.frames();
        (self.media.pts[n - 1] + self.media.last_dur.max(0)) as f64 * self.tick_s()
    }
    /// Median interval between presented frames, seconds.
    pub fn median_interval_s(&self) -> f64 {
        let mut iv: Vec<i64> = self.media.pts.windows(2).map(|w| w[1] - w[0]).collect();
        iv.sort_unstable();
        iv.get(iv.len() / 2).map_or(0.0, |&t| t as f64 * self.tick_s())
    }
}

// ---------------------------------------------------------------- sources

/// The files a session reads, found without reading the trace or the media.
#[derive(Debug, Clone)]
pub struct Sources {
    pub bare: bool,
    pub manifest: Option<PathBuf>,
    pub media: PathBuf,
    pub media_origin: &'static str,
    pub trace: Option<PathBuf>,
    /// The directory a default index goes in, and its name there.
    pub default_index: PathBuf,
    /// The parsed manifest (bare for a video alone).
    pub parsed: Manifest,
}

/// Finds a session's files the way `motion validate` does (a directory holding `session.json`, a
/// manifest, or a video on its own; references resolved with the same path checks), without
/// reading the trace or the media. A reference the checks refuse is an error.
pub fn resolve(input: &Path, media: Option<&Path>) -> Result<Sources> {
    let meta = std::fs::metadata(input).with_context(|| format!("cannot read {}", input.display()))?;
    let (manifest, bare) = if meta.is_dir() {
        let p = input.join(MANIFEST);
        if !p.is_file() {
            bail!("{} has no {MANIFEST}; give the manifest, its directory or a video", input.display());
        }
        (Some(p), false)
    } else if input.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        if !meta.is_file() {
            bail!("{} is not a regular file", input.display());
        }
        (Some(input.to_path_buf()), false)
    } else if meta.is_file() {
        (None, true)
    } else {
        bail!("{} is not a regular file or a directory", input.display());
    };
    if bare && media.is_some() {
        return Err(UsageError("--media pairs a video with a session manifest; the input is already a video".into()).into());
    }
    let Some(mp) = manifest else {
        let name = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
        let dir = input.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        return Ok(Sources {
            bare: true,
            manifest: None,
            media: input.to_path_buf(),
            media_origin: "input",
            trace: None,
            default_index: dir.join(format!("{name}{DEFAULT_NAME}")),
            parsed: Manifest::bare(),
        });
    };
    let base = mp.parent().filter(|b| !b.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
    if std::fs::metadata(&mp)?.len() > session::MAX_MANIFEST_BYTES {
        bail!("{} is larger than {} KiB", mp.display(), session::MAX_MANIFEST_BYTES >> 10);
    }
    let bytes = crate::media::read_limited(&mp, session::MAX_MANIFEST_BYTES).with_context(|| format!("cannot read {}", mp.display()))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| anyhow!("{} is not valid JSON: {e}", mp.display()))?;
    let mut issues = super::Issues::default();
    let parsed = session::parse(&v, MANIFEST, &mut issues);
    let (media_path, origin) = match (media, &parsed.media) {
        (Some(_), Some(m)) => {
            return Err(UsageError(format!(
                "the manifest already names its media (`{}`); --media only pairs a video with a manifest that names none",
                super::quote(m)
            ))
            .into())
        }
        (Some(p), None) => {
            if !std::fs::metadata(p).with_context(|| format!("--media {}", p.display()))?.is_file() {
                return Err(UsageError(format!("--media {} is not a regular file", p.display())).into());
            }
            (p.to_path_buf(), "cli")
        }
        (None, Some(raw)) => {
            if paths::Pattern::parse(raw).map_err(|e| anyhow!("media `{}`: {}", super::quote(raw), e.message))?.is_some() {
                bail!("motion index reads videos only; the session's media is an image sequence");
            }
            (paths::resolve_file(&base, raw).map_err(|e| anyhow!("media `{}`: {} ({})", super::quote(raw), e.message, e.code))?, "manifest")
        }
        (None, None) => return Err(UsageError("the session names no media: pair a video with --media".into()).into()),
    };
    let trace = match &parsed.events {
        Some(raw) => Some(paths::resolve_file(&base, raw).map_err(|e| anyhow!("events `{}`: {} ({})", super::quote(raw), e.message, e.code))?),
        None => None,
    };
    Ok(Sources { bare: false, manifest: Some(mp), media: media_path, media_origin: origin, trace, default_index: base.join(DEFAULT_NAME), parsed })
}

/// SHA-256 and length of a file, read once in 1 MiB blocks.
pub fn fingerprint(p: &Path) -> Result<FileFp> {
    let mut f = std::fs::File::open(p).with_context(|| format!("cannot read {}", p.display()))?;
    if !f.metadata()?.is_file() {
        bail!("{} is not a regular file", p.display());
    }
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok(FileFp { bytes: n, sha256: hex(&h.finalize()) })
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The fingerprints of the sources, in the index's terms.
pub fn source_of(s: &Sources) -> Result<Source> {
    Ok(Source {
        kind: if s.bare { "bare_video" } else { "session" }.into(),
        media_origin: s.media_origin.into(),
        media_name: s.media.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        media: fingerprint(&s.media)?,
        manifest: s.manifest.as_deref().map(fingerprint).transpose()?,
        trace: s.trace.as_deref().map(fingerprint).transpose()?,
    })
}

/// The first bytes of every index this build (and any `retina-motion-index/` format) writes.
pub const INDEX_PREFIX: &[u8] = b"{\"format\":\"retina-motion-index/";

/// Paths an index (and its lock) must never be, besides the session's own files: a query's
/// request file and output directory.
#[derive(Default, Clone, Debug)]
pub struct Protect {
    pub request: Option<PathBuf>,
    pub out: Option<PathBuf>,
}

fn refuse(p: &Path, why: impl std::fmt::Display) -> anyhow::Error {
    UsageError(format!("--index {}: {why}", file_label(p))).into()
}

/// A path's last component, for messages and reports: never the directories a user's files are in.
pub fn file_label(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// Refuses an index path that is a symbolic link, a directory, one of the inputs, the request,
/// inside the output, or inside a published evidence directory (or whose lock file would be one
/// of those). Reads nothing and creates nothing.
pub fn check_index_path(p: &Path, s: &Sources, g: &Protect) -> Result<()> {
    let name = p.file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty() && *n != "." && *n != "..");
    if name.is_none() {
        return Err(refuse(p, "give a file name"));
    }
    if let Ok(m) = std::fs::symlink_metadata(p) {
        if m.file_type().is_symlink() {
            return Err(refuse(p, "is a symbolic link: give the index's own path"));
        }
        if !m.is_file() {
            return Err(refuse(p, "is not a regular file"));
        }
    }
    let lock = lock_path(p);
    let inputs = [
        ("the manifest", s.manifest.as_deref()),
        ("the media", Some(s.media.as_path())),
        ("the trace", s.trace.as_deref()),
        ("the request", g.request.as_deref()),
    ];
    for (what, q) in inputs {
        let Some(q) = q else { continue };
        if same_file(p, q) || same_file(&lock, q) {
            return Err(refuse(p, format!("would replace {what}: give another path")));
        }
    }
    if let Some(out) = &g.out {
        let (a, o) = (std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()), std::path::absolute(out).unwrap_or_else(|_| out.clone()));
        if a.starts_with(&o) || same_file(p, out) {
            return Err(refuse(p, "is inside --out: give another path"));
        }
    }
    if in_evidence_tree(p) {
        return Err(refuse(p, "is inside a published evidence directory: give another path"));
    }
    Ok(())
}

/// Whether `p` (or its lock beside it) would lie anywhere inside a published evidence directory
/// (one holding `evidence.json` and `images/`), its `images/` included. The nearest ancestor of
/// the path that exists is resolved (links, `.` and `..`), and it and every directory above it
/// are checked; the components below it do not exist yet, so none of them is such a directory.
fn in_evidence_tree(p: &Path) -> bool {
    let is_set = |d: &Path| d.join("evidence.json").is_file() && d.join("images").is_dir();
    let parent = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let abs = std::path::absolute(parent).unwrap_or_else(|_| parent.to_path_buf());
    abs.ancestors().find_map(|d| std::fs::canonicalize(d).ok()).is_some_and(|real| real.ancestors().any(is_set))
}

/// What an index path held when a writer checked it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dest {
    Absent,
    /// A Retina index (by its first bytes), with the identity it had.
    Index(super::pin::FileId),
}

/// The checks of [`check_index_path`], then what a writer may do: an absent path may be created,
/// an existing file only replaced when it starts like a Retina index; anything else is refused
/// (a usage error, exit status 2), and so is a lock path that is a link, not a regular file, or
/// holds data. Reads at most the first bytes of the index; creates nothing.
pub fn preflight(p: &Path, s: &Sources, g: &Protect) -> Result<Dest> {
    check_index_path(p, s, g)?;
    let lp = lock_path(p);
    if let Ok(m) = std::fs::symlink_metadata(&lp) {
        if m.file_type().is_symlink() || !m.is_file() {
            return Err(refuse(p, format!("its lock {} is not a regular file", file_label(&lp))));
        }
        if m.len() > 0 {
            return Err(refuse(p, format!("{} holds data: it is not a lock this command made", file_label(&lp))));
        }
    }
    let m = match std::fs::symlink_metadata(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Dest::Absent),
        Err(e) => return Err(anyhow!("{}: {e}", file_label(p))),
        Ok(m) => m,
    };
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = o.open(p).with_context(|| format!("cannot read {}", file_label(p)))?;
    let mut head = [0u8; 64];
    let n = crate::media::read_at(&f, &mut head, 0).unwrap_or(0);
    if n < INDEX_PREFIX.len() || &head[..INDEX_PREFIX.len()] != INDEX_PREFIX {
        return Err(refuse(p, "exists and is not a Retina motion index: it is never replaced (remove it, or give another --index)"));
    }
    let now = f.metadata()?;
    if super::pin::FileId::of(&now) != super::pin::FileId::of(&m) {
        return Err(anyhow!("{} changed while it was checked: run it again", file_label(p)));
    }
    Ok(Dest::Index(super::pin::FileId::of(&m)))
}

fn same_file(a: &Path, b: &Path) -> bool {
    if let (Ok(x), Ok(y)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        if x == y {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    false
}

pub fn lock_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".lock");
    PathBuf::from(s)
}

/// Part of the error a held lock gives (`motion review` and `motion compare` wait for it).
pub const LOCK_HELD: &str = "its lock is held";

/// Takes the index's exclusive lock (released when the file is dropped, also when the process
/// dies). Another writer holding it is an error: two writers never interleave.
fn lock(p: &Path) -> Result<std::fs::File> {
    let lp = lock_path(p);
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = o.open(&lp).with_context(|| format!("cannot open the lock {}", file_label(&lp)))?;
    let m = f.metadata()?;
    if !m.is_file() || m.len() > 0 {
        bail!("{} is not an empty regular file: not a lock this command made", file_label(&lp));
    }
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!("another `motion index` is writing {} ({LOCK_HELD}): try again when it has finished", file_label(p))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(anyhow!("cannot lock {}: {e}", file_label(&lp))),
    }
}

/// Stages of a run, for an observer (tests): after the sources are held open, after they are
/// hashed, after the analysis (index) or the decoding (query), and just before publishing. A
/// query also tells when its cached images are in its private staging directory (`Staged`) and
/// after each image its second pass writes there (`Reencoded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Held,
    Hashed,
    Analysed,
    Decoded,
    BeforePublish,
    Staged,
    Reencoded,
}

/// A callback told each [`Stage`] as the run reaches it; `None` in the command line.
pub type Observer<'a> = Option<&'a dyn Fn(Stage)>;

pub(crate) fn tell(obs: Observer, s: Stage) {
    if let Some(f) = obs {
        f(s)
    }
}

/// Publishes `bytes` at `path` as the writer found it (`dest`), holding the lock:
///
/// - absent: a new temporary file beside it, flushed to disk, moved there by a rename that fails
///   if anything appeared meanwhile (the temporary file is then removed);
/// - a Retina index: the same, but the move swaps the two entries in one step, and the entry
///   swapped out must be the very file that was checked (device, inode, length, times); if it
///   is not, the swap is undone, nothing is lost and the run fails. Only that checked index is
///   then removed. Where the system has no such swap, nothing is replaced and the run fails.
pub fn publish_index(path: &Path, bytes: &[u8], dest: Dest) -> Result<()> {
    use std::io::Write;
    let mut t = crate::media::TempFile::new(path).with_context(|| format!("cannot write beside {}", file_label(path)))?;
    t.file().write_all(bytes)?;
    t.file().sync_all()?;
    match dest {
        Dest::Absent => t.persist_with(path, super::rm03::rename_exclusive).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => anyhow!("{} appeared during the run: nothing was replaced; run it again", file_label(path)),
            std::io::ErrorKind::Unsupported => {
                anyhow!("this file system cannot create {} without the risk of replacing what is there: nothing was written", file_label(path))
            }
            _ => anyhow!("cannot publish {}: {e}", file_label(path)),
        }),
        Dest::Index(id) => {
            let same = |q: &Path| std::fs::symlink_metadata(q).is_ok_and(|m| m.is_file() && super::pin::FileId::of(&m) == id);
            if !same(path) {
                bail!("{} changed since it was checked: nothing was replaced; run it again", file_label(path));
            }
            match super::rm03::rename_exchange(t.path(), path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                    bail!(
                        "this system or file system cannot swap {} in one step, so the old index is never replaced: remove it and run again",
                        file_label(path)
                    )
                }
                Err(e) => bail!("cannot publish {}: {e}", file_label(path)),
            }
            // A rename moves the change time of the file it moves: after the swap, the device,
            // inode, length and modification time say whether it is the checked index.
            let moved = |q: &Path| {
                std::fs::symlink_metadata(q).is_ok_and(|m| {
                    let x = super::pin::FileId::of(&m);
                    m.is_file() && (x.dev, x.ino, x.len, x.mtime_ns) == (id.dev, id.ino, id.len, id.mtime_ns)
                })
            };
            if !moved(t.path()) {
                // Something else was swapped out: put it back where it was. If that fails, the
                // other file stays at the temporary name and is never removed.
                let back = super::rm03::rename_exchange(t.path(), path);
                if back.is_err() {
                    t.keep();
                    bail!("{} changed during the swap and could not be put back: it is beside it under a .part name; nothing was removed", file_label(path));
                }
                bail!("{} changed during the swap: it was put back; nothing was replaced", file_label(path));
            }
            // The checked index is now at the temporary name: dropping `t` removes it.
            drop(t);
            Ok(())
        }
    }
}

// ---------------------------------------------------------------- file format

/// Why an index cannot be used.
#[derive(Debug, Clone, PartialEq)]
pub enum Unusable {
    Missing,
    /// Shorter than its header says, or no complete header: an interrupted or foreign write.
    Partial(String),
    Corrupt(String),
    Incompatible(String),
    Stale(Vec<String>),
}

impl Unusable {
    pub fn status(&self) -> &'static str {
        match self {
            Unusable::Missing => "missing",
            Unusable::Partial(_) => "partial",
            Unusable::Corrupt(_) => "corrupt",
            Unusable::Incompatible(_) => "incompatible",
            Unusable::Stale(_) => "stale",
        }
    }
    pub fn reasons(&self) -> Vec<String> {
        match self {
            Unusable::Missing => vec!["no index at this path: run `retina motion index` first".into()],
            Unusable::Partial(w) | Unusable::Corrupt(w) | Unusable::Incompatible(w) => vec![w.clone()],
            Unusable::Stale(r) => r.clone(),
        }
    }
}

/// Serializes an index: a header line, then the body.
pub fn encode(ix: &Index) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(ix)?;
    let h = Header { format: FORMAT.into(), body_bytes: body.len() as u64, body_sha256: hex(&Sha256::digest(&body)) };
    let mut out = serde_json::to_vec(&h)?;
    out.push(b'\n');
    out.extend_from_slice(&body);
    Ok(out)
}

/// Reads and checks an index file: length, hash, structure and every reference.
pub fn read(p: &Path) -> Result<(Index, u64), Unusable> {
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Unusable::Missing),
        Err(e) => return Err(Unusable::Corrupt(format!("cannot read the index: {e}"))),
    };
    if m.file_type().is_symlink() || !m.is_file() {
        return Err(Unusable::Corrupt("the index path is not a regular file".into()));
    }
    if m.len() > MAX_INDEX_BYTES {
        return Err(Unusable::Corrupt(format!("the index is larger than {} MiB", MAX_INDEX_BYTES >> 20)));
    }
    let bytes = crate::media::read_limited(p, MAX_INDEX_BYTES).map_err(|e| Unusable::Corrupt(format!("cannot read the index: {e}")))?;
    let n = bytes.len() as u64;
    decode(&bytes).map(|ix| (ix, n))
}

/// Parses and checks index bytes.
pub fn decode(bytes: &[u8]) -> Result<Index, Unusable> {
    let Some(nl) = bytes.iter().take(MAX_HEADER + 1).position(|&b| b == b'\n') else {
        return Err(if bytes.len() <= MAX_HEADER {
            Unusable::Partial("the header line is incomplete".into())
        } else {
            Unusable::Corrupt("no header line".into())
        });
    };
    let h: Header = serde_json::from_slice(&bytes[..nl]).map_err(|e| Unusable::Corrupt(format!("the header is not an index header: {e}")))?;
    if h.format != FORMAT {
        return Err(Unusable::Incompatible(format!("format `{}`; this build reads `{FORMAT}`", super::quote(&h.format))));
    }
    let body = &bytes[nl + 1..];
    if (body.len() as u64) < h.body_bytes {
        return Err(Unusable::Partial(format!("the body holds {} of the {} bytes its header announces", body.len(), h.body_bytes)));
    }
    if body.len() as u64 != h.body_bytes {
        return Err(Unusable::Corrupt(format!("the body holds {} bytes, its header announces {}", body.len(), h.body_bytes)));
    }
    if hex(&Sha256::digest(body)) != h.body_sha256 {
        return Err(Unusable::Corrupt("the body does not match its SHA-256".into()));
    }
    let ix: Index =
        serde_json::from_slice(body).map_err(|e| Unusable::Corrupt(format!("the body is not a valid index: {}", super::clip(&e.to_string(), 160))))?;
    if ix.format != FORMAT {
        return Err(Unusable::Incompatible(format!("the body's format `{}` differs from its header's", super::quote(&ix.format))));
    }
    check(&ix).map_err(Unusable::Corrupt)?;
    Ok(ix)
}

fn name_ok(s: &str) -> bool {
    s.len() <= MAX_NAME && !s.chars().any(char::is_control)
}

fn finite_box(b: &[f64; 4]) -> bool {
    b.iter().all(|v| v.is_finite()) && b[2] >= 0.0 && b[3] >= 0.0
}

/// Every field and reference of an index, before anything uses it.
pub fn check(ix: &Index) -> Result<(), String> {
    let n = ix.media.pts.len();
    let (w, h) = (ix.media.width as u64, ix.media.height as u64);
    let e = |m: &str| Err(m.to_string());
    if n == 0 || n > MAX_FRAMES {
        return e("the frame count is out of range");
    }
    if !(1..=65_536).contains(&w) || !(1..=65_536).contains(&h) {
        return e("the picture size is out of range");
    }
    if ix.media.time_base[0] == 0 || ix.media.time_base[1] == 0 {
        return e("the time base is zero");
    }
    if ix.media.pts.windows(2).any(|p| p[1] <= p[0]) {
        return e("presentation times do not rise");
    }
    if !name_ok(&ix.media.container) || !name_ok(&ix.media.codec) || !name_ok(&ix.source.media_name) || !name_ok(&ix.retina) || !name_ok(&ix.algorithm) {
        return e("a name is too long or holds control characters");
    }
    let st = &ix.settings;
    if !name_ok(&ix.mode)
        || !name_ok(&ix.source.kind)
        || !name_ok(&ix.source.media_origin)
        || !name_ok(&st.method)
        || st.targets.len() > regions::MAX_TARGETS
        || !st.targets.iter().all(|t| name_ok(t))
        || st.max_side > regions::MAX_SIDE_RANGE.1
        || st.activity_side > 4096
    {
        return e("a setting is too long or out of range");
    }
    if ix.media.last_dur < 0 || ix.media.pts.iter().any(|&p| p.unsigned_abs() > 1 << 62) {
        return e("a timestamp or duration is out of range");
    }
    for f in [Some(&ix.source.media), ix.source.manifest.as_ref(), ix.source.trace.as_ref()].into_iter().flatten() {
        if f.sha256.len() != 64 || !f.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return e("a fingerprint is not a SHA-256");
        }
    }
    if ix.media.keys.len() > n || ix.media.keys.windows(2).any(|k| k[1] <= k[0]) || ix.media.keys.iter().any(|&k| k >= n) {
        return e("key picture positions are out of order or range");
    }
    let a = &ix.activity;
    if a.changed.len() != n || a.bbox.len() != n || a.size[0] == 0 || a.size[1] == 0 || a.size[0] > 4096 || a.size[1] > 4096 {
        return e("the activity does not cover every frame");
    }
    let in_pic = |b: &[u32; 4]| b[0] as u64 + b[2] as u64 <= w && b[1] as u64 + b[3] as u64 <= h;
    if a.bbox.iter().flatten().any(|b| !in_pic(b)) || a.changed.iter().any(|&c| c as usize > a.size[0] * a.size[1]) {
        return e("an activity box or count is out of range");
    }
    if ix.transitions.len() > MAX_LIST || ix.alerts.len() > MAX_LIST || ix.holds.len() > MAX_LIST {
        return e("a list is longer than an index holds");
    }
    let mut last = 0;
    for t in &ix.transitions {
        if t.first >= t.end || t.end > n || t.first < last || !in_pic(&t.bbox) {
            return e("a transition is out of order or range");
        }
        last = t.end;
    }
    let region_ids: Vec<&str> = ix.regions.iter().map(|r| r.id.as_str()).collect();
    for (i, al) in ix.alerts.iter().enumerate() {
        if al.id != i || al.first >= al.end || al.end > n {
            return e("an alert's frames are out of range");
        }
        if ![&al.source, &al.class, &al.status, &al.scope].iter().all(|s| name_ok(s)) || al.note.as_deref().is_some_and(|s| s.len() > 1024) {
            return e("an alert's name is too long");
        }
        if let Some(r) = &al.region {
            if !region_ids.contains(&r.as_str()) {
                return e("an alert names a region the index does not hold");
            }
        }
        if al.bbox.is_some_and(|b| !finite_box(&b)) {
            return e("an alert's box is not finite");
        }
    }
    for hd in &ix.holds {
        if hd.first >= hd.end || hd.end > n || !name_ok(&hd.cause) {
            return e("a hold is out of range");
        }
    }
    for c in [&ix.coverage.activity, &ix.coverage.track, &ix.coverage.cadence] {
        if c.frames[0] > c.frames[1] || c.frames[1] > n || c.complete_until > n || !name_ok(&c.status) || c.why.as_deref().is_some_and(|s| s.len() > 1024) {
            return e("a coverage range is out of range");
        }
    }
    if ix.regions.len() > regions::MAX_TARGETS + 1 {
        return e("too many regions");
    }
    for (i, r) in ix.regions.iter().enumerate() {
        if !regions::valid_name(&r.id) || region_ids[..i].contains(&r.id.as_str()) {
            return e("a region id is invalid or repeated");
        }
        if !finite_box(&r.bbox)
            || r.obs.len() > MAX_LIST
            || r.obs_until > n
            || r.target.as_deref().is_some_and(|t| !name_ok(t))
            || !name_ok(&r.source)
            || r.why_not_tracked.as_deref().is_some_and(|w| w.len() > 1024)
        {
            return e("a region is out of range");
        }
        let mut prev: Option<usize> = None;
        for o in &r.obs {
            if o.pos >= n || prev.is_some_and(|p| o.pos <= p) || !finite_box(&o.bbox) || !name_ok(&o.state) {
                return e("a region observation is out of order or range");
            }
            prev = Some(o.pos);
        }
    }
    if let Some(t) = &ix.trace {
        if t.actions.len() > MAX_LIST || t.runs.len() > MAX_LIST || t.actions.len() > t.actions_total || t.runs.len() > t.runs_total {
            return e("a trace list is out of range");
        }
        let place_ok = |p: &Place| {
            p.engine_s.is_none_or(f64::is_finite)
                && p.media_s.is_none_or(|m| m.iter().all(|v| v.is_finite()) && m[1] <= m[0] + 1e-9 && m[0] <= m[2] + 1e-9)
                && p.why.as_deref().is_none_or(|s| s.len() <= 1024)
        };
        if !name_ok(&t.alignment) || t.alignment_why.as_deref().is_some_and(|w| w.len() > 1024) {
            return e("the alignment is too long");
        }
        for a in &t.actions {
            if a.occurrence == 0
                || !place_ok(&a.at)
                || a.release.as_ref().is_some_and(|p| !place_ok(p))
                || a.name.as_deref().is_some_and(|s| !name_ok(s))
                || !name_ok(&a.kind)
                || a.release_kind.as_deref().is_some_and(|s| !name_ok(s))
            {
                return e("an action is out of range");
            }
        }
        for r in &t.runs {
            if !matches!(r.run, Value::Null | Value::String(_) | Value::Number(_)) || r.run.as_str().is_some_and(|s| !name_ok(s)) || !name_ok(&r.animation) {
                return e("a run id is not a number, a string or null");
            }
            if r.start.as_ref().is_some_and(|p| !place_ok(p))
                || r.end.as_ref().is_some_and(|p| !place_ok(p))
                || r.target.as_deref().is_some_and(|s| !name_ok(s))
                || !name_ok(&r.status)
            {
                return e("a run is out of range");
            }
        }
        if t.engine_span_s.is_some_and(|s| !(s[0].is_finite() && s[1].is_finite() && s[0] <= s[1])) {
            return e("the anchors' span is not finite");
        }
    }
    Ok(())
}

/// What makes an index stale against the current sources and settings (empty: fresh).
pub fn stale_reasons(ix: &Index, cur: &Source, want: Option<&Settings>) -> Vec<String> {
    let mut r = vec![];
    if ix.algorithm != ALGORITHM {
        r.push(format!("algorithm_changed: the index was built by analysis `{}`, this build runs `{ALGORITHM}`", super::quote(&ix.algorithm)));
    }
    if ix.retina != env!("CARGO_PKG_VERSION") {
        r.push(format!("retina_version_changed: built by Retina {}, this is {}", super::quote(&ix.retina), env!("CARGO_PKG_VERSION")));
    }
    let s = &ix.source;
    if s.kind != cur.kind {
        r.push(format!("input_kind_changed: {} then, {} now", s.kind, cur.kind));
    }
    if s.media_origin != cur.media_origin {
        r.push(format!("media_origin_changed: {} then, {} now", s.media_origin, cur.media_origin));
    }
    if s.media != cur.media {
        r.push(format!(
            "media_changed: {} bytes with SHA-256 {}… then, {} bytes with {}… now",
            s.media.bytes,
            &s.media.sha256[..12],
            cur.media.bytes,
            &cur.media.sha256[..12.min(cur.media.sha256.len())]
        ));
    }
    let file = |what: &str, a: &Option<FileFp>, b: &Option<FileFp>, r: &mut Vec<String>| match (a, b) {
        (Some(x), Some(y)) if x != y => r.push(format!("{what}_changed: its bytes differ from the indexed ones")),
        (Some(_), None) => r.push(format!("{what}_removed: the index read one, the session now has none")),
        (None, Some(_)) => r.push(format!("{what}_added: the session now has one the index did not read")),
        _ => {}
    };
    file("manifest", &s.manifest, &cur.manifest, &mut r);
    file("trace", &s.trace, &cur.trace, &mut r);
    if let Some(w) = want {
        let a = &ix.settings;
        if a.method != w.method {
            r.push(format!("settings_differ: method {} in the index, {} asked", a.method, w.method));
        }
        if a.max_side != w.max_side {
            r.push(format!("settings_differ: max_side {} in the index, {} asked", a.max_side, w.max_side));
        }
        if a.targets != w.targets {
            r.push(format!("settings_differ: targets {:?} in the index, {:?} asked", a.targets, w.targets));
        }
        if (a.activity_side, a.activity_delta, a.activity_min_px, a.activity_merge) != (w.activity_side, w.activity_delta, w.activity_min_px, w.activity_merge)
        {
            r.push("settings_differ: the activity measure differs".into());
        }
    }
    r
}

/// The analysis settings asked for: given flags, else the defaults.
pub fn settings(method: Option<&str>, max_side: Option<usize>, targets: &[String]) -> Result<Settings> {
    let m = match method {
        None => super::estimate::DEFAULT_METHOD,
        Some(m) => Method::parse(m).ok_or_else(|| UsageError(format!("--method `{}`: block or flow", super::quote(m))))?,
    };
    let max_side = max_side.unwrap_or(regions::DEFAULT_MAX_SIDE);
    if !(regions::MAX_SIDE_RANGE.0..=regions::MAX_SIDE_RANGE.1).contains(&max_side) {
        return Err(UsageError(format!("--max-side {max_side}: from {} to {}", regions::MAX_SIDE_RANGE.0, regions::MAX_SIDE_RANGE.1)).into());
    }
    if targets.len() > regions::MAX_TARGETS {
        return Err(UsageError(format!("at most {} --target regions", regions::MAX_TARGETS)).into());
    }
    Ok(Settings {
        method: m.name().into(),
        max_side,
        targets: targets.to_vec(),
        activity_side: ACTIVITY_SIDE,
        activity_delta: ACTIVITY_DELTA,
        activity_min_px: ACTIVITY_MIN_PX,
        activity_merge: ACTIVITY_MERGE,
    })
}

// ---------------------------------------------------------------- build

pub struct BuildOpts {
    pub input: PathBuf,
    pub media: Option<PathBuf>,
    pub index: Option<PathBuf>,
    pub targets: Vec<String>,
    pub method: Option<String>,
    pub max_side: Option<usize>,
    /// Rebuild even when the index is fresh.
    pub force: bool,
    /// Paths the index must not be (a query's request and output).
    pub protect: Protect,
}

/// CPU seconds (user + system) and peak resident memory (KiB) of this process so far.
pub fn usage() -> (Option<f64>, Option<u64>) {
    #[cfg(unix)]
    {
        // SAFETY: getrusage writes into the struct it is given.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } == 0 {
            let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
            #[cfg(target_os = "macos")]
            let kib = u.ru_maxrss as u64 / 1024;
            #[cfg(not(target_os = "macos"))]
            let kib = u.ru_maxrss as u64;
            return (Some(s(u.ru_utime) + s(u.ru_stime)), Some(kib));
        }
    }
    (None, None)
}

fn r6(x: f64) -> f64 {
    super::r9((x * 1e6).round() / 1e6)
}

/// `retina motion index`: (report, exit status).
pub fn index_cmd(o: &BuildOpts) -> Result<(Value, i32)> {
    index_cmd_with(o, None, None)
}

/// [`index_cmd`] reading the sources through `held` when given (a query's own, so that the
/// index and the pixels come from the same files), and telling `obs` each stage.
pub fn index_cmd_with(o: &BuildOpts, held: Option<&super::pin::Pins>, obs: Observer) -> Result<(Value, i32)> {
    let want = settings(o.method.as_deref(), o.max_side, &o.targets)?;
    let t0 = Instant::now();
    let src = resolve(&o.input, o.media.as_deref())?;
    let path = o.index.clone().unwrap_or_else(|| src.default_index.clone());
    // Refused before anything is created: no lock beside a file that is not an index.
    preflight(&path, &src, &o.protect)?;
    let _lock = lock(&path)?;
    // Checked again under the lock: what is there now is what may be replaced.
    let dest = preflight(&path, &src, &o.protect)?;
    let own;
    let pins = match held {
        Some(p) => p,
        None => {
            own = super::pin::Pins::open(&src)?;
            &own
        }
    };
    tell(obs, Stage::Held);
    let t_resolve = t0.elapsed().as_secs_f64();
    let t1 = Instant::now();
    let before = pins.source(&src)?;
    tell(obs, Stage::Hashed);
    let t_hash = t1.elapsed().as_secs_f64();
    if !o.force && dest != Dest::Absent {
        if let Ok((ix, bytes)) = read(&path) {
            if stale_reasons(&ix, &before, Some(&want)).is_empty() {
                let (cpu, rss) = usage();
                let r = json!({
                    "retina_motion": SCHEMA, "preview": PREVIEW, "command": "motion index", "report_version": REPORT_VERSION,
                    "index": {"file": file_label(&path), "status": "fresh", "action": "reused: the sources, settings and versions are unchanged (--force rebuilds)", "bytes": bytes, "format": FORMAT, "algorithm": ALGORITHM},
                    "cost": {"stages_s": {"input_validation": r6(t_resolve), "hashing": r6(t_hash)}, "decoded_frames": 0, "cpu_s": cpu.map(r6), "max_rss_kib": rss},
                });
                return Ok((r, 0));
            }
        }
    }
    let (ix, cost) = match analyse(o, &src, &want, &before, pins)? {
        Ok(v) => v,
        Err(report) => return Ok((report, 3)),
    };
    tell(obs, Stage::Analysed);
    let t2 = Instant::now();
    // Every stage read the held files; a change made to them in place, or a rename over a
    // session path, fails the run before anything is written.
    pins.check()?;
    pins.check_paths()?;
    let bytes = encode(&ix)?;
    tell(obs, Stage::BeforePublish);
    publish_index(&path, &bytes, dest)?;
    let t_write = t2.elapsed().as_secs_f64();
    let (cpu, rss) = usage();
    let mut stages = cost.stages;
    stages.insert("input_validation".into(), json!(r6(t_resolve)));
    stages.insert("hashing".into(), json!(r6(t_hash)));
    stages.insert("check_and_write".into(), json!(r6(t_write)));
    let r = json!({
        "retina_motion": SCHEMA, "preview": PREVIEW, "command": "motion index", "report_version": REPORT_VERSION,
        "index": {"file": file_label(&path), "status": "built", "replaced": matches!(dest, Dest::Index(_)), "bytes": bytes.len(), "format": FORMAT, "algorithm": ALGORITHM},
        "source": {"kind": ix.source.kind, "media_origin": ix.source.media_origin, "media_name": ix.source.media_name, "media_bytes": ix.source.media.bytes,
                   "manifest": ix.source.manifest.is_some(), "trace": ix.source.trace.is_some(), "read_through_descriptors": super::pin::by_descriptor()},
        "settings": ix.settings,
        "summary": summary(&ix),
        "coverage": ix.coverage,
        "cost": {"stages_s": stages, "decoded_frames": cost.decoded, "decoded_frames_total": cost.decoded.values().sum::<usize>(), "frames": ix.frames(), "cpu_s": cpu.map(r6), "max_rss_kib": rss},
        "claims": [
            "the index keeps what the earlier stages measured: presentation timestamps, activity, the events of motion track and the timing gaps and holds of motion cadence; it adds no interpretation",
            "engine times are placed on the media only through two or more consistent anchors, inside their span; anything else is unplaced",
            "lists the earlier stages cut, and frames they did not analyse, are recorded in coverage and never read as nothing found",
        ],
    });
    Ok((r, 0))
}

pub const REPORT_VERSION: u32 = 1;
pub const PREVIEW: &str = "development preview of Retina Motion RM-05; not part of a release";

pub fn summary(ix: &Index) -> Value {
    let mut by_class = std::collections::BTreeMap::<String, usize>::new();
    for a in ix.alerts.iter().filter(|a| a.alert) {
        *by_class.entry(a.class.clone()).or_default() += 1;
    }
    json!({
        "frames": ix.frames(),
        "duration_s": r6(ix.end_s() - ix.pts_s(0)),
        "first_pts_s": r6(ix.pts_s(0)),
        "transitions": ix.transitions.len(),
        "changing_frames": ix.activity.changed.iter().filter(|&&c| c >= ACTIVITY_MIN_PX).count(),
        "alerts": ix.alerts.iter().filter(|a| a.alert).count(),
        "alerts_by_class": by_class,
        "descriptions": ix.alerts.iter().filter(|a| !a.alert).count(),
        "holds": ix.holds.len(),
        "regions": ix.regions.iter().map(|r| json!({"id": r.id, "tracked": r.tracked, "target": r.target})).collect::<Vec<_>>(),
        "actions": ix.trace.as_ref().map(|t| t.actions_total),
        "runs": ix.trace.as_ref().map(|t| t.runs_total),
        "alignment": ix.trace.as_ref().map(|t| t.alignment.clone()),
    })
}

struct Cost {
    stages: serde_json::Map<String, Value>,
    decoded: std::collections::BTreeMap<String, usize>,
}

/// Runs the analysis. `Err(report)` when the session is invalid.
fn analyse(o: &BuildOpts, src: &Sources, want: &Settings, fp: &Source, pins: &super::pin::Pins) -> Result<std::result::Result<(Index, Cost), Value>> {
    let mut stages = serde_json::Map::new();
    let mut decoded = std::collections::BTreeMap::new();
    let t = Instant::now();
    let reads = pins.reads();
    let l =
        validate::load_full(&validate::Opts { input: o.input.clone(), media: o.media.clone(), timeline: false, pinned: Some(reads.clone()) }, false, false)?;
    stages.insert("session_read".into(), json!(r6(t.elapsed().as_secs_f64())));
    if !l.valid {
        return Ok(Err(json!({
            "retina_motion": SCHEMA, "preview": PREVIEW, "command": "motion index", "report_version": REPORT_VERSION,
            "valid": false, "why": "the session is invalid: nothing is indexed",
            "errors": l.report["errors"], "warnings": l.report["warnings"], "issue_counts": l.report["issue_counts"],
        })));
    }
    if l.sequence.is_some() {
        bail!("motion index reads videos only; the session's media is an image sequence");
    }
    let tv = l.video.as_ref().ok_or_else(|| anyhow!("the session has no readable video"))?;
    let n = tv.frames.len();
    if n == 0 {
        bail!("the video has no presented frame");
    }
    if n > MAX_FRAMES {
        bail!("{n} frames: an index holds at most {MAX_FRAMES}");
    }
    let tick = tv.tb.0 as f64 / tv.tb.1 as f64;
    let pts: Vec<i64> = tv.frames.iter().map(|f| f.pts).collect();
    if pts.windows(2).any(|w| w[1] <= w[0]) {
        bail!("presentation times do not rise: the timeline cannot be indexed");
    }
    let mut media = Media {
        container: tv.container.clone(),
        codec: tv.codec.clone(),
        width: tv.width,
        height: tv.height,
        time_base: [tv.tb.0, tv.tb.1],
        last_dur: tv.frames.last().map_or(0, |f| f.dur),
        keys: tv.frames.iter().filter(|f| f.key).map(|f| f.pos).collect(),
        pts,
    };

    // Activity: one decode on the CPU, a small luma picture per frame.
    let t = Instant::now();
    let (activity, transitions, n_act) = activity(&pins.media.read_path, &mut media)?;
    stages.insert("activity".into(), json!(r6(t.elapsed().as_secs_f64())));
    decoded.insert("activity".into(), n_act);

    // Timing gaps and holds (motion cadence: one more decode, of exact copies).
    let t = Instant::now();
    let (cad, _) = super::cadence::cadence(&super::cadence::Opts {
        input: o.input.clone(),
        media: o.media.clone(),
        timing_only: false,
        search_window: None,
        events: None,
        pinned: Some(reads.clone()),
    })?;
    stages.insert("cadence".into(), json!(r6(t.elapsed().as_secs_f64())));
    decoded.insert("cadence".into(), n);

    // Regions and events (motion track: one more decode).
    let manifest_regions: Vec<Value> = if src.bare { vec![] } else { l.manifest.echo.get("regions").and_then(Value::as_array).cloned().unwrap_or_default() };
    let mut regs: Vec<RegionIx> = vec![];
    let mut targets: Vec<String> = vec![];
    let picture = |w: u32, h: u32| format!("{PICTURE_REGION}=0,0,{w},{h}");
    if !want.targets.is_empty() {
        for (i, t) in want.targets.iter().enumerate() {
            let s = regions::parse_spec(t, "target", i, (!src.bare).then_some(&manifest_regions))?;
            regs.push(RegionIx {
                id: s.id.clone(),
                source: s.source.into(),
                bbox: s.bx,
                target: manifest_regions.iter().find(|r| r["id"].as_str() == Some(&s.id)).and_then(|r| r["target"].as_str()).map(String::from),
                tracked: true,
                why_not_tracked: None,
                obs: vec![],
                obs_until: 0,
            });
            targets.push(t.clone());
        }
    } else {
        for r in &manifest_regions {
            let Some(id) = r["id"].as_str() else { continue };
            let b: Vec<f64> = r["box"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
            let mut ri = RegionIx {
                id: id.into(),
                source: "manifest".into(),
                bbox: if b.len() == 4 { [b[0], b[1], b[2], b[3]] } else { [0.0; 4] },
                target: r["target"].as_str().map(String::from),
                tracked: false,
                why_not_tracked: None,
                obs: vec![],
                obs_until: 0,
            };
            let why = if r["space"] != "media_px" {
                Some("declared in the manifest's coordinates (bbox): never mapped to media pixels")
            } else if b.len() != 4 || b[2] < regions::MIN_REGION_PX || b[3] < regions::MIN_REGION_PX {
                Some("smaller than the tracker's 8x8 media pixels")
            } else if b[0] < 0.0 || b[1] < 0.0 || b[0] + b[2] > media.width as f64 || b[1] + b[3] > media.height as f64 {
                Some("reaches outside the picture")
            } else if targets.len() >= regions::MAX_TARGETS {
                Some("the tracker follows at most 8 regions")
            } else if !regions::valid_name(id) {
                Some("its id is not a region name")
            } else {
                None
            };
            match why {
                Some(w) => ri.why_not_tracked = Some(w.into()),
                None => {
                    ri.tracked = true;
                    targets.push(id.into());
                }
            }
            if regs.len() <= regions::MAX_TARGETS && regs.iter().all(|x| x.id != ri.id) && regions::valid_name(&ri.id) {
                regs.push(ri);
            }
        }
    }
    let pseudo = targets.is_empty();
    if pseudo {
        targets.push(picture(media.width, media.height));
    }
    let track_end = n.min(track::MAX_FRAMES);
    let t = Instant::now();
    let not_run = |why: String| Analysed { status: "not_run".into(), frames: [0, 0], complete_until: 0, listed: 0, total: 0, why: Some(why) };
    let tr: std::result::Result<(Value, bool), String> = if track_end >= 2 {
        match track::track(&track::Opts {
            input: o.input.clone(),
            media: o.media.clone(),
            targets: targets.clone(),
            reference: None,
            frames: (track_end < n).then(|| format!("0..{track_end}")),
            method: Some(want.method.clone()),
            max_side: Some(want.max_side),
            pinned: Some(reads.clone()),
        }) {
            Ok(r) => Ok(r),
            // A region given on the command line that the tracker refuses is the caller's mistake.
            Err(e) if !want.targets.is_empty() && e.downcast_ref::<UsageError>().is_some() => return Err(e),
            // Otherwise the index is built without the tracker's events, and says why.
            Err(e) => Err(format!("motion track could not run: {}", super::clip(&format!("{e:#}"), 300))),
        }
    } else {
        Err("fewer than two frames".into())
    };
    stages.insert("track".into(), json!(r6(t.elapsed().as_secs_f64())));
    decoded.insert("track".into(), if tr.is_ok() { track_end } else { 0 });

    let (mut alerts, track_cov) = match &tr {
        Ok((r, _)) => track_alerts(r, n, track_end, pseudo, &mut regs),
        Err(why) => {
            for g in regs.iter_mut() {
                if g.tracked {
                    g.tracked = false;
                    g.why_not_tracked = Some(why.clone());
                }
            }
            (vec![], not_run(why.clone()))
        }
    };

    // Cadence: timing gaps (missing frames) and holds, with their attributed causes.
    let obs = &cad["observations"];
    let mut cad_listed = 0u64;
    let mut cad_total = 0u64;
    let mut cad_until = n;
    let gaps = &obs["timing_gaps"];
    for (key, status, alert) in [("gaps", "gap", true), ("possible", "possible_gap", true)] {
        let list = gaps[key].as_array().cloned().unwrap_or_default();
        let total = gaps[format!("{key}_total")].as_u64().unwrap_or(list.len() as u64);
        cad_listed += list.len() as u64;
        cad_total += total;
        push_gaps(&mut alerts, &list, status, alert, n);
        if (list.len() as u64) < total {
            cad_until = cad_until.min(last_frame(&list));
        }
    }
    if let Some(amb) = gaps.get("ambiguous_against_container") {
        let list = amb["listed"].as_array().cloned().unwrap_or_default();
        let total = amb["total"].as_u64().unwrap_or(list.len() as u64);
        cad_listed += list.len() as u64;
        cad_total += total;
        push_gaps(&mut alerts, &list, "ambiguous_against_container", true, n);
        if (list.len() as u64) < total {
            cad_until = cad_until.min(last_frame(&list));
        }
    }
    let causes: Vec<(usize, usize, String)> = cad["attribution"]["events"]
        .as_array()
        .map(|v| {
            v.iter().filter_map(|e| Some((e["frames"][0].as_u64()? as usize, e["frames"][1].as_u64()? as usize, e["cause"].as_str()?.to_string()))).collect()
        })
        .unwrap_or_default();
    let mut holds = vec![];
    let hl = obs["holds"]["holds"].as_array().cloned().unwrap_or_default();
    let htotal = obs["holds"]["holds_total"].as_u64().unwrap_or(hl.len() as u64);
    cad_listed += hl.len() as u64;
    cad_total += htotal;
    if (hl.len() as u64) < htotal {
        cad_until = cad_until.min(hl.iter().filter_map(|h| h["frame_range"][1].as_u64()).max().unwrap_or(0) as usize);
    }
    for h in &hl {
        let (Some(a), Some(b)) = (h["frame_range"][0].as_u64(), h["frame_range"][1].as_u64()) else { continue };
        let (a, b) = (a as usize, (b as usize).min(n));
        if a >= b {
            continue;
        }
        let cause = causes.iter().find(|c| c.0 == a && c.1 == b).map_or("unknown".to_string(), |c| super::clip(&c.2, 64));
        if cause == "app_stall" || cause == "recorder_gap" {
            alerts.push(Alert {
                id: 0,
                source: "cadence".into(),
                class: "hold".into(),
                status: cause.clone(),
                alert: true,
                scope: "global".into(),
                region: None,
                first: a,
                end: b,
                bbox: None,
                note: Some("exact copies of the decoded samples, attributed by motion cadence".into()),
            });
        }
        holds.push(Hold { first: a, end: b, pause: h["pause"] == json!(true), cause });
    }
    let cad_cov = Analysed {
        status: if cad_listed < cad_total { "partial" } else { "complete" }.into(),
        frames: [0, n],
        complete_until: cad_until,
        listed: cad_listed,
        total: cad_total,
        why: (cad_listed < cad_total).then(|| format!("motion cadence listed {cad_listed} of {cad_total} gaps and holds")),
    };
    alerts.sort_by(|a, b| a.first.cmp(&b.first).then(a.end.cmp(&b.end)).then(a.source.cmp(&b.source)).then(a.class.cmp(&b.class)));
    // More alerts than an index holds: the later ones are dropped, and both lists are partial
    // from the first dropped alert on.
    let (mut track_cov, mut cad_cov) = (track_cov, cad_cov);
    if alerts.len() > MAX_LIST {
        let from = alerts[MAX_LIST].first;
        for c in [&mut track_cov, &mut cad_cov] {
            c.status = "partial".into();
            c.complete_until = c.complete_until.min(from);
            let w = format!("the index holds at most {MAX_LIST} alerts: frames from {from} on may hold alerts it dropped");
            c.why = Some(match c.why.take() {
                Some(x) => format!("{x}; {w}"),
                None => w,
            });
        }
    }
    alerts.truncate(MAX_LIST);
    for (i, a) in alerts.iter_mut().enumerate() {
        a.id = i;
    }
    // Pseudo-region events were dropped; keep only regions the index holds.
    alerts.retain(|a| a.region.as_ref().is_none_or(|r| regs.iter().any(|g| &g.id == r)));
    for (i, a) in alerts.iter_mut().enumerate() {
        a.id = i;
    }

    // Trace: actions and runs, placed on the media through the anchors.
    let t = Instant::now();
    let trace_ix = l.trace.as_ref().map(|tr| trace_index(tr, &l.manifest, &l.report, tick));
    stages.insert("trace".into(), json!(r6(t.elapsed().as_secs_f64())));

    let ix = Index {
        format: FORMAT.into(),
        algorithm: ALGORITHM.into(),
        retina: env!("CARGO_PKG_VERSION").into(),
        source: fp.clone(),
        settings: want.clone(),
        mode: if src.bare { "bare".into() } else { l.manifest.mode.name().into() },
        coverage: Coverage {
            activity: Analysed {
                status: "complete".into(),
                frames: [0, n],
                complete_until: n,
                listed: transitions.len() as u64,
                total: transitions.len() as u64,
                why: None,
            },
            track: track_cov,
            cadence: cad_cov,
        },
        media,
        activity,
        transitions,
        alerts,
        holds,
        regions: regs,
        trace: trace_ix,
    };
    check(&ix).map_err(|e| anyhow!("internal: the index built fails its own check: {e}"))?;
    Ok(Ok((ix, Cost { stages, decoded })))
}

/// The alerts and region observations of a `motion track` report, and how complete they are: a
/// list the report cut, or frames it did not analyse, make it `partial` from that frame on.
pub fn track_alerts(r: &Value, n: usize, track_end: usize, pseudo: bool, regs: &mut [RegionIx]) -> (Vec<Alert>, Analysed) {
    let mut alerts = vec![];
    let total = r["events_total"].as_u64().unwrap_or(0);
    let evs = r["events"].as_array().cloned().unwrap_or_default();
    let listed = r["events_listed"].as_u64().unwrap_or(evs.len() as u64);
    for e in &evs {
        let scope = e["scope"].as_str().unwrap_or("global");
        let region = e["region"].as_str().map(String::from);
        if pseudo && region.as_deref() == Some(PICTURE_REGION) {
            continue;
        }
        let (Some(a), Some(b)) = (e["frames"][0].as_u64(), e["frames"][1].as_u64()) else { continue };
        let (a, b) = (a as usize, (b as usize).max(a as usize + 1).min(n));
        if a >= n {
            continue;
        }
        let class = super::clip(e["class"].as_str().unwrap_or("unknown"), 64);
        let status = super::clip(e["status"].as_str().unwrap_or("unknown"), 64);
        let bbox = e["box"].as_array().filter(|v| v.len() == 4).map(|v| [0, 1, 2, 3].map(|i| v[i].as_f64().unwrap_or(f64::NAN))).filter(finite_box);
        alerts.push(Alert {
            id: 0,
            source: "track".into(),
            alert: !INFO_CLASSES.contains(&class.as_str()),
            class,
            status,
            scope: super::clip(scope, 64),
            region,
            first: a,
            end: b,
            bbox,
            note: e["reasons"].as_array().and_then(|v| v.first()).and_then(Value::as_str).map(|s| super::clip(s, 200)),
        });
    }
    // Events are listed in frame order and pruned from the end: past the last listed one, the
    // list says nothing.
    let cut = listed < total;
    let until = if cut { evs.iter().filter_map(|e| e["frames"][0].as_u64()).max().map_or(0, |x| x as usize) } else { track_end };
    let cov = Analysed {
        status: if cut || track_end < n { "partial" } else { "complete" }.into(),
        frames: [0, track_end],
        complete_until: until.min(track_end),
        listed,
        total,
        why: {
            let mut w = vec![];
            if cut {
                w.push(format!("motion track listed {listed} of {total} events: frames from {until} on may hold unlisted events"));
            }
            if track_end < n {
                w.push(format!("motion track analyses at most {} frames: frames from {track_end} on were not analysed", track::MAX_FRAMES));
            }
            (!w.is_empty()).then(|| w.join("; "))
        },
    };
    for reg in regs.iter_mut().filter(|g| g.tracked) {
        let Some(obs) = r["tracks"][&reg.id]["observations"].as_array() else { continue };
        for ob in obs {
            let (Some(pos), Some(st)) = (ob["pos"].as_u64(), ob["state"].as_str()) else { continue };
            let Some(b) = ob["box"].as_array().filter(|v| v.len() == 4) else { continue };
            let bx = [0, 1, 2, 3].map(|i| b[i].as_f64().unwrap_or(f64::NAN));
            if (pos as usize) < n && finite_box(&bx) && reg.obs.last().is_none_or(|l| l.pos < pos as usize) {
                reg.obs.push(Obs { pos: pos as usize, state: super::clip(st, 64), bbox: bx });
            }
        }
        // Observations past the listing limit are not listed: boxes are known only before.
        let listed_obs = r["tracks"][&reg.id]["observations"].as_array().map_or(0, |v| v.len());
        reg.obs_until = if listed_obs >= track::MAX_OBSERVATIONS { reg.obs.last().map_or(0, |o| o.pos + 1) } else { track_end };
    }
    (alerts, cov)
}

fn last_frame(list: &[Value]) -> usize {
    list.iter().filter_map(|g| g["frames"][1].as_u64()).max().unwrap_or(0) as usize
}

fn push_gaps(alerts: &mut Vec<Alert>, list: &[Value], status: &str, alert: bool, n: usize) {
    for g in list {
        let (Some(a), Some(b)) = (g["frames"][0].as_u64(), g["frames"][1].as_u64()) else { continue };
        let (a, b) = (a as usize, (b as usize + 1).min(n));
        if a >= b {
            continue;
        }
        let missing = g["missing_frames"].as_array().map(|m| m.iter().filter_map(Value::as_u64).collect::<Vec<_>>()).unwrap_or_default();
        alerts.push(Alert {
            id: 0,
            source: "cadence".into(),
            class: "timing_gap".into(),
            status: status.into(),
            alert,
            scope: "global".into(),
            region: None,
            first: a,
            end: b,
            bbox: None,
            note: Some(format!("between frames {a} and {}: {missing:?} frames missing (motion cadence)", b - 1)),
        });
    }
}

/// One CPU decode of every presented frame as a small luma picture; returns the activity, the
/// transitions and the frames decoded.
fn activity(path: &Path, media: &mut Media) -> Result<(Activity, Vec<Transition>, usize)> {
    let mut v = crate::media::decode::Video::open(path).with_context(|| format!("cannot decode {}", path.display()))?;
    let n = media.pts.len();
    if v.frames() != n {
        bail!("the decoder sees {} frames and the timestamps {n}", v.frames());
    }
    v.hwaccel = crate::media::hwdec::Request::parse(Some("none"), None).expect("none is a known hwaccel");
    // The picture as decoded and displayed (rotation applied, sample aspect ratio not): every box
    // and crop is in these pixels, so the index records them, not the container's display size.
    (media.width, media.height) = (v.width, v.height);
    let (mw, mh) = (media.width as usize, media.height as usize);
    let k = ACTIVITY_SIDE as f64 / mw.max(mh) as f64;
    let (tw, th) = if k < 1.0 { (((mw as f64 * k).round() as usize).max(8), ((mh as f64 * k).round() as usize).max(8)) } else { (mw, mh) };
    let full = v.info.full_range;
    let want: Vec<usize> = (0..n).collect();
    let mut changed = vec![0u32; n];
    let mut bbox: Vec<Option<[u32; 4]>> = vec![None; n];
    let mut prev: Option<Vec<u8>> = None;
    let mut got = 0usize;
    let (fx, fy) = (mw as f64 / tw as f64, mh as f64 / th as f64);
    v.decode(
        &want,
        tw * th + 64,
        |_, p| crate::media::frame::gray(p, full, tw, th),
        |d, g| {
            got += 1;
            if let Some(p) = &prev {
                let (mut c, mut x0, mut y0, mut x1, mut y1) = (0u32, usize::MAX, usize::MAX, 0usize, 0usize);
                for y in 0..th {
                    for x in 0..tw {
                        let i = y * tw + x;
                        if g[i].abs_diff(p[i]) >= ACTIVITY_DELTA {
                            c += 1;
                            x0 = x0.min(x);
                            y0 = y0.min(y);
                            x1 = x1.max(x);
                            y1 = y1.max(y);
                        }
                    }
                }
                changed[d] = c;
                if c > 0 {
                    let bx0 = ((x0 as f64 * fx).floor() as u32).min(media.width - 1);
                    let by0 = ((y0 as f64 * fy).floor() as u32).min(media.height - 1);
                    let bx1 = (((x1 + 1) as f64 * fx).ceil() as u32).min(media.width);
                    let by1 = (((y1 + 1) as f64 * fy).ceil() as u32).min(media.height);
                    bbox[d] = Some([bx0, by0, bx1 - bx0, by1 - by0]);
                }
            }
            prev = Some(g);
        },
    )
    .with_context(|| format!("cannot decode {}", path.display()))?;
    if got != n {
        bail!("{got} of {n} frames could be decoded: the file may be truncated or damaged");
    }
    let transitions = transitions_of(&changed, &bbox);
    Ok((Activity { size: [tw, th], changed, bbox }, transitions, got))
}

/// Maximal runs of changing frames, joined across at most [`ACTIVITY_MERGE`] quiet frames.
pub fn transitions_of(changed: &[u32], bbox: &[Option<[u32; 4]>]) -> Vec<Transition> {
    let mut out: Vec<Transition> = vec![];
    for k in 1..changed.len() {
        if changed[k] < ACTIVITY_MIN_PX {
            continue;
        }
        let b = bbox[k].unwrap_or([0, 0, 0, 0]);
        let full = out.len() >= MAX_LIST;
        match out.last_mut() {
            Some(t) if k <= t.end + ACTIVITY_MERGE => {
                t.end = k + 1;
                t.bbox = union_u(t.bbox, b);
                t.peak_px = t.peak_px.max(changed[k]);
            }
            _ if full => break,
            _ => out.push(Transition { first: k, end: k + 1, bbox: b, peak_px: changed[k] }),
        }
    }
    out
}

fn union_u(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    if a[2] == 0 || a[3] == 0 {
        return b;
    }
    if b[2] == 0 || b[3] == 0 {
        return a;
    }
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
    [x0, y0, x1 - x0, y1 - y0]
}

/// The trace's markers, inputs and runs, with their media times through the anchors.
fn trace_index(tr: &trace::Trace, m: &Manifest, report: &Value, tick: f64) -> TraceIx {
    let anchors: Vec<Anchor> = m
        .anchors
        .iter()
        .enumerate()
        .map(|(i, a)| Anchor { engine_s: a.engine_s, media_s: a.media_pts_s, bound_s: a.uncertainty_s + tick / 2.0, index: i })
        .collect();
    let al = align::align(&anchors);
    let (fit, status, why): (Option<align::Fit>, &str, Option<&str>) = match al {
        Alignment::Fitted { fit, .. } => (Some(fit), "aligned", None),
        Alignment::OffsetOnly { .. } => (None, "offset_only", Some("one anchor gives an offset at one moment only: engine times elsewhere are not placed")),
        Alignment::None => (None, "unknown", Some("no anchors: engine time is not placed on the media")),
        Alignment::Contradictory { .. } => (None, "contradictory", Some("the anchors contradict each other: nothing is placed")),
    };
    let step = m.step_s();
    let span = fit.as_ref().map(|f| f.span());
    let place = |st: &trace::Stamp| -> Place {
        let e = st.t.or_else(|| Some(st.f? as f64 * step?));
        let Some(e) = e.filter(|x| x.is_finite()) else {
            return Place { engine_s: None, media_s: None, why: Some("the row has no engine time".into()) };
        };
        let Some(f) = &fit else {
            return Place { engine_s: Some(e), media_s: None, why: why.map(String::from) };
        };
        let (lo, hi) = f.span();
        if e < lo - 1e-9 || e > hi + 1e-9 {
            return Place { engine_s: Some(e), media_s: None, why: Some("outside the anchors' engine span: not placed".into()) };
        }
        let (est, a, b) = f.map(e);
        if !(est.is_finite() && a.is_finite() && b.is_finite()) {
            return Place { engine_s: Some(e), media_s: None, why: Some("the alignment gives no finite bound here".into()) };
        }
        Place { engine_s: Some(e), media_s: Some([est, a.min(est), b.max(est)]), why: None }
    };
    let name = |s: Option<trace::Sym>| s.map(|x| super::clip(tr.names.get(x), MAX_NAME));
    // Markers and inputs in trace order (by line), numbered per kind and name.
    let mut acts: Vec<ActionIx> = vec![];
    for (sym, st) in &tr.markers {
        acts.push(ActionIx { kind: "marker".into(), name: name(Some(*sym)), occurrence: 0, line: st.line, at: place(st), release: None, release_kind: None });
    }
    for g in &tr.gestures {
        let Some(st) = g.press.or(g.release) else { continue };
        acts.push(ActionIx {
            kind: "input".into(),
            name: name(g.target),
            occurrence: 0,
            line: st.line,
            at: place(&st),
            release: g.press.and(g.release).map(|r| place(&r)),
            release_kind: g.release_kind.map(String::from),
        });
    }
    acts.sort_by_key(|a| a.line);
    let actions_total = acts.len();
    acts.truncate(MAX_LIST);
    let mut seen: std::collections::HashMap<(String, Option<String>), usize> = Default::default();
    for a in acts.iter_mut() {
        let k = seen.entry((a.kind.clone(), a.name.clone())).or_default();
        *k += 1;
        a.occurrence = *k;
    }
    let runs: Vec<RunIx> = tr
        .runs
        .iter()
        .take(MAX_LIST)
        .map(|r| RunIx {
            animation: super::clip(tr.names.get(r.id), MAX_NAME),
            run: match r.run {
                Some(trace::Ident::Int(i)) if i.abs() < (1i128 << 53) => json!(i as i64),
                Some(trace::Ident::Int(i)) => json!(i.to_string()),
                Some(trace::Ident::Str(s)) => json!(super::clip(tr.names.get(s), MAX_NAME)),
                None => Value::Null,
            },
            line: r.start.or(r.end).map_or(0, |s| s.line),
            status: r.status().into(),
            target: name(r.target),
            start: r.start.as_ref().map(place),
            end: r.end.as_ref().map(place),
            overlapped: r.overlap_count,
        })
        .collect();
    TraceIx {
        complete: report["trace"]["complete"] == json!(true),
        alignment: status.into(),
        alignment_why: why.map(String::from),
        engine_span_s: span.map(|s| [s.0, s.1]),
        actions: acts,
        actions_total,
        runs_total: tr.runs.len(),
        runs,
    }
}

/// A plain-text summary of an index report.
pub fn text(r: &Value) -> String {
    let mut s = String::new();
    if r["valid"] == json!(false) {
        s.push_str(&format!("invalid session: {}\n", r["why"].as_str().unwrap_or("")));
        return s;
    }
    let ix = &r["index"];
    s.push_str(&format!("index {} ({}, {} bytes)\n", ix["file"].as_str().unwrap_or(""), ix["status"].as_str().unwrap_or(""), ix["bytes"]));
    if let Some(sm) = r.get("summary") {
        s.push_str(&format!(
            "frames {}  transitions {}  alerts {}  holds {}  actions {}  runs {}  alignment {}\n",
            sm["frames"], sm["transitions"], sm["alerts"], sm["holds"], sm["actions"], sm["runs"], sm["alignment"]
        ));
    }
    if let Some(c) = r.get("coverage") {
        for k in ["activity", "track", "cadence"] {
            s.push_str(&format!("  {k}: {}{}\n", c[k]["status"].as_str().unwrap_or(""), c[k]["why"].as_str().map(|w| format!(" ({w})")).unwrap_or_default()));
        }
    }
    s.push_str(&format!("decoded frames {}  cpu {} s  peak memory {} KiB\n", r["cost"]["decoded_frames_total"], r["cost"]["cpu_s"], r["cost"]["max_rss_kib"]));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Index {
        let n = 6;
        Index {
            format: FORMAT.into(),
            algorithm: ALGORITHM.into(),
            retina: env!("CARGO_PKG_VERSION").into(),
            source: Source {
                kind: "bare_video".into(),
                media_origin: "input".into(),
                media_name: "clip.mp4".into(),
                media: FileFp { bytes: 10, sha256: "0".repeat(64) },
                manifest: None,
                trace: None,
            },
            settings: settings(None, None, &[]).unwrap(),
            mode: "bare".into(),
            media: Media {
                container: "mp4".into(),
                codec: "h264".into(),
                width: 64,
                height: 48,
                time_base: [1, 90000],
                pts: (0..n as i64).map(|k| k * 3000).collect(),
                last_dur: 3000,
                keys: vec![0],
            },
            activity: Activity { size: [64, 48], changed: vec![0; n], bbox: vec![None; n] },
            transitions: vec![],
            alerts: vec![],
            holds: vec![],
            coverage: Coverage {
                activity: Analysed { status: "complete".into(), frames: [0, n], complete_until: n, listed: 0, total: 0, why: None },
                track: Analysed { status: "complete".into(), frames: [0, n], complete_until: n, listed: 0, total: 0, why: None },
                cadence: Analysed { status: "complete".into(), frames: [0, n], complete_until: n, listed: 0, total: 0, why: None },
            },
            regions: vec![],
            trace: None,
        }
    }

    #[test]
    fn an_index_round_trips_and_damage_is_named() {
        let ix = tiny();
        let b = encode(&ix).unwrap();
        assert_eq!(decode(&b).unwrap(), ix);
        // Truncated: partial. One byte changed: corrupt. Another format: incompatible.
        assert!(matches!(decode(&b[..b.len() - 5]), Err(Unusable::Partial(_))));
        let mut c = b.clone();
        let k = c.len() - 10;
        c[k] ^= 0x20;
        assert!(matches!(decode(&c), Err(Unusable::Corrupt(_))));
        let s = String::from_utf8(b.clone()).unwrap().replacen(FORMAT, "retina-motion-index/9", 1);
        assert!(matches!(decode(s.as_bytes()), Err(Unusable::Incompatible(_))));
        let mut extra = b.clone();
        extra.extend_from_slice(b"  ");
        assert!(matches!(decode(&extra), Err(Unusable::Corrupt(_))));
        assert!(matches!(decode(b"{\"format\""), Err(Unusable::Partial(_))));
    }

    /// A body whose hash is right but whose references are wrong is refused by the check.
    #[test]
    fn inconsistent_bodies_are_refused() {
        let bad: Vec<Box<dyn Fn(&mut Index)>> = vec![
            Box::new(|i| i.media.pts[3] = i.media.pts[2]),
            Box::new(|i| i.activity.changed.pop().map(|_| ()).unwrap_or(())),
            Box::new(|i| i.transitions.push(Transition { first: 4, end: 9, bbox: [0, 0, 1, 1], peak_px: 3 })),
            Box::new(|i| {
                i.alerts.push(Alert {
                    id: 0,
                    source: "track".into(),
                    class: "cut".into(),
                    status: "candidate".into(),
                    alert: true,
                    scope: "region".into(),
                    region: Some("nowhere".into()),
                    first: 1,
                    end: 2,
                    bbox: None,
                    note: None,
                })
            }),
            Box::new(|i| i.activity.bbox[2] = Some([60, 0, 10, 10])),
            Box::new(|i| i.media.keys = vec![0, 7]),
            Box::new(|i| i.source.media.sha256 = "../../etc".into()),
            Box::new(|i| {
                i.trace = Some(TraceIx {
                    complete: true,
                    alignment: "aligned".into(),
                    alignment_why: None,
                    engine_span_s: Some([0.0, 1.0]),
                    actions: vec![],
                    actions_total: 0,
                    runs: vec![RunIx {
                        animation: "a".into(),
                        run: json!([1]),
                        line: 1,
                        status: "completed".into(),
                        target: None,
                        start: None,
                        end: None,
                        overlapped: 0,
                    }],
                    runs_total: 1,
                })
            }),
        ];
        for (k, f) in bad.iter().enumerate() {
            let mut ix = tiny();
            f(&mut ix);
            let b = encode(&ix).unwrap();
            assert!(matches!(decode(&b), Err(Unusable::Corrupt(_))), "case {k}");
        }
    }

    #[test]
    fn stale_reasons_name_each_change() {
        let ix = tiny();
        let cur = ix.source.clone();
        assert!(stale_reasons(&ix, &cur, Some(&ix.settings)).is_empty());
        let mut c = cur.clone();
        c.media.sha256 = "1".repeat(64);
        assert!(stale_reasons(&ix, &c, None)[0].starts_with("media_changed"));
        let mut c = cur.clone();
        c.trace = Some(FileFp { bytes: 1, sha256: "2".repeat(64) });
        assert!(stale_reasons(&ix, &c, None)[0].starts_with("trace_added"));
        let w = settings(Some("block"), None, &[]).unwrap();
        assert!(stale_reasons(&ix, &cur, Some(&w))[0].starts_with("settings_differ: method"));
        let mut old = tiny();
        old.algorithm = "rm05-activity-0".into();
        assert!(stale_reasons(&old, &cur, None)[0].starts_with("algorithm_changed"));
    }

    /// A report whose event list was cut is partial from its last listed event on, never complete;
    /// frames past motion track's limit are not analysed; pseudo-region events are dropped.
    #[test]
    fn cut_track_lists_are_not_read_as_complete() {
        let ev = |c: &str, a: u64, region: Option<&str>| json!({"class": c, "status": "candidate", "scope": if region.is_some() {"region"} else {"global"}, "region": region, "frames": [a, a + 1], "box": [1.0, 1.0, 4.0, 4.0]});
        let r = json!({"events_total": 5000, "events_listed": 2, "events": [ev("cut", 10, None), ev("flash", 40, Some(PICTURE_REGION))]});
        let (al, cov) = track_alerts(&r, 100, 100, true, &mut []);
        assert_eq!(al.len(), 1);
        assert_eq!((cov.status.as_str(), cov.complete_until), ("partial", 40));
        assert!(cov.why.unwrap().contains("listed 2 of 5000"));
        let r = json!({"events_total": 1, "events_listed": 1, "events": [ev("cut", 10, None)]});
        let (_, cov) = track_alerts(&r, 30_000, track::MAX_FRAMES, false, &mut []);
        assert_eq!((cov.status.as_str(), cov.complete_until, cov.frames), ("partial", track::MAX_FRAMES, [0, track::MAX_FRAMES]));
        let r = json!({"events_total": 1, "events_listed": 1, "events": [ev("cut", 10, None)]});
        let (_, cov) = track_alerts(&r, 100, 100, false, &mut []);
        assert_eq!(cov.status, "complete");
        // Both a cut list and a recording longer than the tracker's limit: both reasons.
        let r = json!({"events_total": 5000, "events_listed": 2, "events": [ev("cut", 10, None), ev("cut", 900, None)]});
        let (_, cov) = track_alerts(&r, 30_000, track::MAX_FRAMES, false, &mut []);
        let why = cov.why.unwrap();
        assert!(why.contains("listed 2 of 5000") && why.contains("were not analysed"), "{why}");
        assert_eq!((cov.complete_until, cov.frames), (900, [0, track::MAX_FRAMES]));
    }

    #[test]
    fn transitions_join_short_pauses_only() {
        let ch = [0, 5, 5, 0, 0, 5, 0, 0, 0, 5];
        let bb: Vec<Option<[u32; 4]>> = ch.iter().map(|&c| (c > 0).then_some([1, 1, 2, 2])).collect();
        let t = transitions_of(&ch, &bb);
        assert_eq!(t.iter().map(|t| (t.first, t.end)).collect::<Vec<_>>(), vec![(1, 6), (9, 10)]);
    }
}
