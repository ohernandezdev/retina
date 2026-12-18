//! Native media: MP4 and Matroska/WebM demux, MP4 mux, H.264/HEVC/VP8/VP9/AV1 decode, H.264
//! encode, audio decode and analysis. No external programs: everything is Rust or statically
//! linked C/C++ (OpenH264, libopus, libwebp).

pub mod audio;
pub mod codec;
pub mod decode;
pub mod encode;
pub mod flac;
pub mod frame;
pub mod guard;
pub mod h264;
pub mod h264raw;
pub mod hevc;
pub mod hwdec;
pub mod mkv;
pub mod mkvmux;
pub mod mp4;
pub mod mux;
pub mod nut;
pub mod streams;
pub mod tags;
pub mod vpxenc;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Bytes the process can still map under its address-space limit (`ulimit -v`,
/// `RLIMIT_AS`): `None` when there is no limit or it cannot be read (other systems).
pub fn address_space_left() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: getrlimit writes the struct it is given.
        if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut lim) } != 0 || lim.rlim_cur == libc::RLIM_INFINITY {
            return None;
        }
        let pages: u64 = std::fs::read_to_string("/proc/self/statm").ok()?.split_whitespace().next()?.parse().ok()?;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let used = pages.saturating_mul(u64::try_from(page).ok()?);
        // `rlim_t` is not 64 bits on every Linux target.
        #[allow(clippy::unnecessary_cast)]
        let limit = lim.rlim_cur as u64;
        Some(limit.saturating_sub(used))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The whole of a file that is read into memory (subtitles, scripts, lists, images), up to `max`
/// bytes: an endless or huge one is refused before it fills the memory.
pub fn read_limited(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    read_limited_from(File::open(path)?, max)
}

/// [`read_limited`] from a reader.
pub fn read_limited_from(r: impl io::Read, max: u64) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut v = vec![];
    r.take(max + 1).read_to_end(&mut v)?;
    if v.len() as u64 > max {
        return Err(io::Error::other(format!("larger than the {} MiB read of such a file", max >> 20)));
    }
    Ok(v)
}

/// A file read from its start by positional reads only: it neither uses nor moves the open
/// file's own offset, which every handle duplicated from it shares (`dup`, `try_clone`, and on
/// macOS an open of `/dev/fd/N`). Each reader keeps its own position.
#[derive(Debug)]
pub struct ReadAt {
    file: std::sync::Arc<File>,
    pos: u64,
}

impl ReadAt {
    pub fn new(file: std::sync::Arc<File>) -> ReadAt {
        ReadAt { file, pos: 0 }
    }
}

impl io::Read for ReadAt {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = read_at(&self.file, buf, self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

/// [`read_limited`] as UTF-8 text.
pub fn read_text(path: &Path, max: u64) -> io::Result<String> {
    String::from_utf8(read_limited(path, max)?).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))
}

/// Fails with a clear message when `bytes` (with room for the work around them) would not fit
/// under the process's address-space limit: a failed allocation deep in a decoder or a thread
/// would abort the process instead of reporting the error.
pub fn reserve_check(bytes: u64, what: &str) -> anyhow::Result<()> {
    const ROOM: u64 = 96 << 20;
    if let Some(left) = address_space_left() {
        if bytes.saturating_add(ROOM) > left {
            anyhow::bail!(
                "not enough memory for {what}: about {} MiB are needed and {} MiB are left under the process's address-space limit (ulimit -v): cut or join fewer clips at once, or raise the limit",
                (bytes + ROOM) >> 20,
                left >> 20
            );
        }
    }
    Ok(())
}

/// Reads into `buf` from `pos` without moving a shared cursor (Unix `pread`); on Windows
/// `seek_read` moves the handle's cursor, which nothing else in Retina relies on.
pub(crate) fn read_at(f: &File, buf: &mut [u8], pos: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_at(f, buf, pos)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::FileExt::seek_read(f, buf, pos)
    }
}

/// Fills `buf` from `pos`; fails with `UnexpectedEof` when the file ends first.
pub(crate) fn read_exact_at(f: &File, mut buf: &mut [u8], mut pos: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match read_at(f, buf, pos) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "failed to fill whole buffer")),
            Ok(n) => {
                buf = &mut buf[n..];
                pos += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// A new file next to `dest`, created exclusively (`create_new`: never an existing file, a
/// symlink or a hard link, so neither an input nor another run's output can be truncated) under
/// a name no other writer uses (`.<name>.<pid>.<n>.part`). Removed on drop unless
/// [`TempFile::persist`] renamed it over `dest`.
pub struct TempFile {
    path: PathBuf,
    file: Option<File>,
    kept: bool,
}

impl TempFile {
    pub fn new(dest: &Path) -> io::Result<TempFile> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = dest.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "out".into());
        loop {
            let n = N.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".{name}.{}.{n}.part", std::process::id()));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => return Ok(TempFile { path, file: Some(f), kept: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1_000_000 => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file(&mut self) -> &mut File {
        self.file.as_mut().expect("open until persisted")
    }

    /// Close the file and move it to `dest` with `rename` (an exclusive move, for example); on
    /// failure the temporary file is removed.
    pub fn persist_with(mut self, dest: &Path, rename: impl FnOnce(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
        self.file.take();
        rename(&self.path, dest)?;
        self.kept = true;
        Ok(())
    }

    /// Never remove what is at the temporary path (it may no longer be this file).
    pub fn keep(mut self) {
        self.file.take();
        self.kept = true;
    }

    /// Close the file and rename it over `dest`.
    pub fn persist(mut self, dest: &Path) -> io::Result<()> {
        self.file.take();
        std::fs::rename(&self.path, dest)?;
        self.kept = true;
        Ok(())
    }
}

/// Write `bytes` to `dest` through a new [`TempFile`] renamed over it. The rename replaces
/// whatever entry `dest` is (a file, or a symlink, which is never followed); a directory at
/// `dest` is an error and is left as it is.
pub fn write_new(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    if std::fs::symlink_metadata(dest).is_ok_and(|m| m.is_dir()) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is a directory", dest.display())));
    }
    let mut tmp = TempFile::new(dest)?;
    tmp.file().write_all(bytes)?;
    tmp.file().flush()?;
    tmp.persist(dest)
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.kept {
            self.file.take();
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
