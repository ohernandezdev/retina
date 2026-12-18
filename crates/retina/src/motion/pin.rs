//! Sources held open for one run (RM-05): every stage of `motion index` and `motion query` reads
//! the manifest, the trace and the media through the descriptors opened at the start, so that a
//! file renamed over a source while the run reads it cannot mix two sources in one result.
//!
//! The manifest and the trace are read from the held files themselves, from their start, by
//! positional reads: no reader depends on the open file's offset, which handles duplicated from
//! one share. The media is opened by its readers through the descriptor's own name,
//! `/proc/self/fd/N` on Linux and Android, `/dev/fd/N` on macOS: both name the open file itself,
//! whatever happens to its path. On macOS such an open shares the held file's offset, and every
//! media reader uses positional reads only, so that offset is never used. A change made to the
//! same file in place moves its change time (`ctime`), which nobody can set back, and the run
//! compares it with the time it saw at the start. Elsewhere (Windows) the media is read through
//! its path again, and the run can only check, at the end, that each path still names a file
//! with the same length and modification time: a weaker guarantee, documented as such.

use super::index::{FileFp, Source, Sources};
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::path::{Path, PathBuf};

/// What identifies a file's content for the length of a run: its device and inode (Unix), its
/// length, and its modification and change times in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}

impl FileId {
    pub fn of(m: &std::fs::Metadata) -> FileId {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            FileId {
                dev: m.dev(),
                ino: m.ino(),
                len: m.len(),
                mtime_ns: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
                ctime_ns: m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128,
            }
        }
        #[cfg(not(unix))]
        {
            let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
            FileId { dev: 0, ino: 0, len: m.len(), mtime_ns: t, ctime_ns: t }
        }
    }
}

/// One source file held open.
pub struct Pin {
    /// The path the session names (resolved).
    pub path: PathBuf,
    pub file: std::sync::Arc<File>,
    pub id: FileId,
    /// The path every stage reads through: the descriptor's own name where the system has one,
    /// else `path`.
    pub read_path: PathBuf,
}

/// The descriptor's own name: `/proc/self/fd/N` (Linux, Android), `/dev/fd/N` (macOS).
fn fd_path(f: &File) -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::io::AsRawFd;
        let p = PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()));
        return p.exists().then_some(p);
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::os::unix::io::AsRawFd;
        let p = PathBuf::from(format!("/dev/fd/{}", f.as_raw_fd()));
        return p.exists().then_some(p);
    }
    #[allow(unreachable_code)]
    {
        let _ = f;
        None
    }
}

/// Whether reads go through the descriptors on this system.
pub fn by_descriptor() -> bool {
    cfg!(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))
}

impl Pin {
    pub fn open(path: &Path) -> Result<Pin> {
        let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
        let m = file.metadata()?;
        if !m.is_file() {
            bail!("{} is not a regular file", path.display());
        }
        let read_path = fd_path(&file).unwrap_or_else(|| path.to_path_buf());
        Ok(Pin { path: path.to_path_buf(), id: FileId::of(&m), file: std::sync::Arc::new(file), read_path })
    }

    /// SHA-256 and length of the held file, read from its start through the descriptor.
    pub fn fingerprint(&self) -> Result<FileFp> {
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut at = 0u64;
        loop {
            let k = crate::media::read_at(&self.file, &mut buf, at)?;
            if k == 0 {
                break;
            }
            h.update(&buf[..k]);
            at += k as u64;
        }
        Ok(FileFp { bytes: at, sha256: super::index::hex(&h.finalize()) })
    }

    /// Why the held file is no longer what the run started from, if it is not: changed in place
    /// (length, modification or change time), or, where reads go through the path, replaced.
    pub fn changed(&self) -> Option<String> {
        let now = match self.file.metadata() {
            Ok(m) => FileId::of(&m),
            Err(e) => return Some(format!("{} cannot be checked: {e}", name(&self.path))),
        };
        // A rename over the path also moves the held file's change time (its link count
        // changed): say which happened when the path tells.
        if now != self.id && !self.still_at_path() {
            return Some(format!("{} was replaced while this run read it", name(&self.path)));
        }
        if now != self.id {
            return Some(format!("{} was changed in place (or renamed away and back) while this run read it", name(&self.path)));
        }
        if !by_descriptor() {
            match std::fs::metadata(&self.path) {
                Ok(m) if FileId::of(&m) == self.id => {}
                _ => return Some(format!("{} was replaced while this run read it", name(&self.path))),
            }
        }
        None
    }

    /// Whether the session's path still names the held file (a rename over it says no). Without
    /// inode numbers (Windows), the length and modification time stand in.
    pub fn still_at_path(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|m| {
            let id = FileId::of(&m);
            if cfg!(unix) {
                (id.dev, id.ino) == (self.id.dev, self.id.ino)
            } else {
                (id.len, id.mtime_ns) == (self.id.len, self.id.mtime_ns)
            }
        })
    }
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The sources of one run, held open.
pub struct Pins {
    pub media: Pin,
    pub manifest: Option<Pin>,
    pub trace: Option<Pin>,
}

impl Pins {
    pub fn open(s: &Sources) -> Result<Pins> {
        Ok(Pins {
            media: Pin::open(&s.media)?,
            manifest: s.manifest.as_deref().map(Pin::open).transpose()?,
            trace: s.trace.as_deref().map(Pin::open).transpose()?,
        })
    }

    /// The fingerprints of the held files, in the index's terms.
    pub fn source(&self, s: &Sources) -> Result<Source> {
        Ok(Source {
            kind: if s.bare { "bare_video" } else { "session" }.into(),
            media_origin: s.media_origin.into(),
            media_name: name(&s.media),
            media: self.media.fingerprint()?,
            manifest: self.manifest.as_ref().map(Pin::fingerprint).transpose()?,
            trace: self.trace.as_ref().map(Pin::fingerprint).transpose()?,
        })
    }

    /// What `motion validate`'s reader reads from: the held manifest and trace, and the media
    /// through its read path.
    pub fn reads(&self) -> super::validate::Pinned {
        super::validate::Pinned {
            manifest: self.manifest.as_ref().map(|p| p.file.clone()),
            media: Some(self.media.read_path.clone()),
            trace: self.trace.as_ref().map(|p| p.file.clone()),
        }
    }

    /// Fails when any held source changed in place (or, without descriptors, was replaced).
    pub fn check(&self) -> Result<()> {
        for p in [Some(&self.media), self.manifest.as_ref(), self.trace.as_ref()].into_iter().flatten() {
            if let Some(w) = p.changed() {
                return Err(anyhow!("{w}: nothing was written; run it again"));
            }
        }
        Ok(())
    }

    /// Fails when a session path no longer names the file the run read.
    pub fn check_paths(&self) -> Result<()> {
        for p in [Some(&self.media), self.manifest.as_ref(), self.trace.as_ref()].into_iter().flatten() {
            if !p.still_at_path() {
                return Err(anyhow!("{} was replaced while this run read it: nothing was written; run it again", name(&p.path)));
            }
        }
        Ok(())
    }
}
