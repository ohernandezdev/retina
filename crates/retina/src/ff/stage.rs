//! Where output files are written. A job never opens its destination: it writes a new file next
//! to it and publishes it after encoding and stream transfers succeed. Each rename (-y) or
//! link (no overwrite) is atomic. There is no transaction across several names.
//!
//! An output that is one of the job's inputs is refused before anything is written. Files are
//! compared by identity (device and inode), so a hard link, a symlink or `./name` is the same
//! file as `name`.

use super::input::{InFile, Kind};
use anyhow::{anyhow, bail, Result};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The identity of a regular file, whatever name it is reached by.
#[cfg(unix)]
fn id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
fn id(p: &Path) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    /// BY_HANDLE_FILE_INFORMATION.
    #[repr(C)]
    #[derive(Default)]
    struct Info {
        attributes: u32,
        times: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut Info) -> i32;
    }
    let f = std::fs::File::open(p).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file()))?;
    let mut i = Info::default();
    // SAFETY: the handle is open for the call and `i` is a BY_HANDLE_FILE_INFORMATION.
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as *mut _, &mut i) };
    (ok != 0).then(|| (i.volume as u64, (i.index_high as u64) << 32 | i.index_low as u64))
}

/// Whether two names are one existing file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    id(a).is_some_and(|i| Some(i) == id(b))
}

/// The files one job reads, and the files it writes besides its outputs (a filter's statistics).
/// The job's graph is built and finished on one thread.
#[derive(Default)]
struct Job {
    inputs: Vec<(usize, (u64, u64))>,
    auxiliary: BTreeSet<(u64, u64)>,
    destinations: BTreeSet<PathBuf>,
    output_ids: BTreeSet<(u64, u64)>,
    overwrite: Option<bool>,
    side: Vec<Staged>,
}

thread_local! {
    static JOB: RefCell<Job> = RefCell::default();
}

/// Holds the state of one job; its end forgets it and removes what was not committed.
pub struct Scope(());

impl Drop for Scope {
    fn drop(&mut self) {
        let old = JOB.with(|j| std::mem::take(&mut *j.borrow_mut()));
        drop(old);
    }
}

/// Start a job that reads `files`.
pub fn begin(files: &[InFile], overwrite: Option<bool>) -> Scope {
    let mut inputs = vec![];
    for (k, f) in files.iter().enumerate() {
        if f.spec.format.as_deref() == Some("lavfi") {
            continue;
        }
        // Standard input may be a file (`< in.mp4`), read through a temporary copy.
        if super::input::is_stdin(&f.spec.path) || shown(&f.spec.path) == "pipe:" {
            inputs.extend(id(Path::new("/dev/stdin")).map(|i| (k, i)));
        }
        inputs.extend(id(Path::new(&f.spec.path)).map(|i| (k, i)));
        if let Kind::Images { files, .. } | Kind::Concat { files } = &f.kind {
            inputs.extend(files.iter().filter_map(|p| id(p)).map(|i| (k, i)));
        }
    }
    JOB.with(|j| *j.borrow_mut() = Job { inputs, overwrite, ..Default::default() });
    Scope(())
}

/// A filter can discover an input after output names have been reserved.
pub fn auxiliary(path: &Path) -> Result<()> {
    if let Some(i) = id(path) {
        JOB.with(|j| {
            let mut j = j.borrow_mut();
            j.auxiliary.insert(i);
            if j.output_ids.contains(&i) {
                bail!("Output same as auxiliary input {} - exiting", path.display());
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// An error when `path` is a file the job reads.
pub fn refuse_input(path: &str) -> Result<()> {
    let name = descriptor(path).map(|n| format!("/dev/fd/{n}"));
    let Some(i) = id(Path::new(name.as_deref().unwrap_or(path))) else { return Ok(()) };
    if JOB.with(|j| j.borrow().auxiliary.contains(&i)) {
        bail!("Output {path} same as auxiliary input - exiting");
    }
    match JOB.with(|j| j.borrow().inputs.iter().find(|x| x.1 == i).map(|x| x.0)) {
        Some(k) => bail!("Output {path} same as Input #{k} - exiting (Retina cannot edit existing files in place)"),
        None => Ok(()),
    }
}

/// Include pipes and devices when checking two output destinations. Stat
/// the original symlink, since a pipe's /proc target is not a filesystem name.
#[cfg(unix)]
fn destination_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
fn destination_id(path: &Path) -> Option<(u64, u64)> {
    id(path)
}

/// Reserve each name once, including aliases of a file that does not exist yet
/// (canonical parent and final symlink target), hard links and pipe spellings.
pub fn reserve(name: &str) -> Result<()> {
    refuse_input(name)?;
    let fd = descriptor(name);
    let path = match fd {
        Some(n) => PathBuf::from(format!("/dev/fd/{n}")),
        None => followed(Path::new(name)),
    };
    let identity = destination_id(if fd.is_some() { &path } else { Path::new(name) });
    let key = if fd.is_some() {
        path.clone()
    } else {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        dir.canonicalize().unwrap_or_else(|_| dir.to_owned()).join(path.file_name().unwrap_or_default())
    };
    JOB.with(|j| {
        let mut j = j.borrow_mut();
        if !j.destinations.insert(key) || identity.is_some_and(|i| !j.output_ids.insert(i)) {
            bail!("Output destination '{name}' requested more than once");
        }
        if !direct(name) && path.exists() {
            match j.overwrite {
                Some(true) => {}
                Some(false) => bail!("File '{name}' already exists. Exiting."),
                None => bail!("File '{name}' already exists. Overwrite? [y/N] Not overwriting - exiting"),
            }
        }
        Ok(())
    })
}

/// The open descriptor a name stands for (`-`, `pipe:3`, `/dev/stdout`, `/dev/fd/3`).
pub(crate) fn descriptor(path: &str) -> Option<i32> {
    match path {
        "-" | "pipe:" | "/dev/stdout" => Some(1),
        "/dev/stderr" => Some(2),
        _ => ["pipe:", "/dev/fd/", "/proc/self/fd/"].iter().find_map(|p| path.strip_prefix(p)).and_then(|n| n.parse().ok()),
    }
}

/// Standard output, a FIFO or a socket: bytes go there in order, once.
pub fn pipe(path: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if std::fs::metadata(path).is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket()) {
            return true;
        }
    }
    path == "-" || path.starts_with("pipe:")
}

/// A name that is written as it is: an open descriptor, a pipe or a device. There is no file to
/// lose, and none to rename over it. What the name leads to decides, not where it is: /dev/shm
/// holds ordinary files.
pub fn direct(path: &str) -> bool {
    pipe(path) || descriptor(path).is_some() || std::fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir())
}

/// Open a name that [`direct`] accepts.
pub fn open_direct(path: &str) -> Result<Box<dyn Write + Send>> {
    let f = match descriptor(path) {
        Some(1) => return Ok(Box::new(std::io::BufWriter::new(std::io::stdout()))),
        Some(2) => return Ok(Box::new(std::io::stderr())),
        // The descriptor itself, where it stands: opening its file again would write from the start.
        #[cfg(unix)]
        Some(n) => {
            use std::os::fd::FromRawFd;
            // SAFETY: dup takes any number; the new descriptor is owned by this File alone.
            match unsafe { libc::dup(n) } {
                -1 => Err(std::io::Error::last_os_error()),
                d => Ok(unsafe { std::fs::File::from_raw_fd(d) }),
            }
        }
        _ => std::fs::OpenOptions::new().write(true).open(path),
    };
    Ok(Box::new(std::io::BufWriter::new(f.map_err(|e| anyhow!("{path}: {}", reason(&e)))?)))
}

/// The file a name leads to: a symlink keeps its place and the file it names is replaced.
pub(crate) fn followed(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&p) {
            Ok(l) if l.is_absolute() => p = l,
            Ok(l) => p = p.parent().unwrap_or(Path::new("")).join(l),
            Err(_) => break,
        }
    }
    p
}

/// A file being written next to its destination. Dropped without [`Staged::commit`], it is
/// removed.
#[derive(Debug)]
pub struct Staged {
    /// The name the user gave.
    name: String,
    tmp: PathBuf,
    dest: PathBuf,
    /// The destination is a pipe or a device: the finished bytes are copied there.
    through: bool,
    kept: bool,
}

impl Staged {
    /// A new, empty file for `name`. The destination is checked (its directory, whether it may
    /// be written) and left alone.
    pub fn new(name: impl AsRef<Path>) -> Result<Staged> {
        let (name, dest) = (&*name.as_ref().to_string_lossy(), followed(name.as_ref()));
        match std::fs::metadata(&dest) {
            Ok(m) if m.is_dir() => bail!("{name}: Is a directory"),
            Ok(m) if !m.is_file() => bail!("{name}: cannot replace a pipe or device with a regular file"),
            // Opened, never truncated: a file that may not be written is not replaced either.
            Ok(_) => drop(std::fs::OpenOptions::new().write(true).open(&dest).map_err(|e| anyhow!("{name}: {}", reason(&e)))?),
            Err(_) => {}
        }
        let file = dest.file_name().ok_or_else(|| anyhow!("{name}: not a file name"))?.to_string_lossy().into_owned();
        let dir = dest.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        Staged::create(name, &file, &dir, dest, false)
    }

    /// A file for a destination that is a pipe or a device, for the formats that are written
    /// whole. It waits in the system's temporary directory.
    pub fn through(name: &str) -> Result<Staged> {
        Staged::create(name, "out", &std::env::temp_dir(), PathBuf::from(name), true)
    }

    /// A file for what comes on standard input; removed with this value.
    pub fn spool(end: &str) -> Result<Staged> {
        Staged::create("standard input", &format!("stdin.{end}"), &std::env::temp_dir(), PathBuf::new(), true)
    }

    fn create(name: &str, file: &str, dir: &Path, dest: PathBuf, through: bool) -> Result<Staged> {
        static N: AtomicU64 = AtomicU64::new(0);
        // The ending says the format to some writers. The rest stays within a name's 255 bytes.
        let end = file.rfind('.').filter(|&i| i > 0 && file.len() - i <= 16).map_or("", |i| &file[i..]);
        let mut cut = file.len().min(180);
        while !file.is_char_boundary(cut) {
            cut -= 1;
        }
        loop {
            let n = N.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(".{}.retina-{}-{n}{end}", &file[..cut], std::process::id()));
            // Registered first: a signal between the two lines finds the name.
            pending(|p| p.insert(tmp.clone()));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
                Ok(_) => return Ok(Staged { name: name.to_string(), tmp, dest, through, kept: false }),
                Err(e) => {
                    pending(|p| p.remove(&tmp));
                    match e.kind() {
                        std::io::ErrorKind::AlreadyExists if n < 1_000_000_000 => {}
                        std::io::ErrorKind::PermissionDenied => bail!(
                            "{name}: cannot create a file in {} (an output is written next to its place, then renamed over it): {}",
                            dir.display(),
                            reason(&e)
                        ),
                        _ => bail!("{name}: {}", reason(&e)),
                    }
                }
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.tmp
    }

    /// Publish this file alone. The edit engine can also be writing to a
    /// temporary file inside a larger job, which must keep its own side files.
    pub(crate) fn commit(mut self, overwrite: bool) -> Result<()> {
        if self.through {
            let mut r = std::fs::File::open(&self.tmp)?;
            let mut w = open_direct(&self.name)?;
            std::io::copy(&mut r, &mut w).and_then(|_| w.flush()).map_err(|e| anyhow!("{}: {}", self.name, reason(&e)))?;
            return Ok(());
        }
        if !overwrite {
            // A second existence check alone would still race a concurrent
            // creator. Link under the new name atomically, then Drop unlinks tmp.
            std::fs::hard_link(&self.tmp, &self.dest).map_err(|e| anyhow!("{}: {}", self.name, reason(&e)))?;
            return Ok(());
        }
        if let Ok(m) = std::fs::metadata(&self.dest) {
            if !m.is_file() {
                bail!("{}: destination is no longer a regular file", self.name);
            }
            let _ = std::fs::set_permissions(&self.tmp, m.permissions());
        }
        std::fs::rename(&self.tmp, &self.dest).map_err(|e| anyhow!("{}: {}", self.name, reason(&e)))?;
        self.kept = true;
        pending(|p| p.remove(&self.tmp));
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.tmp);
            pending(|p| p.remove(&self.tmp));
        }
    }
}

/// A file for a format that is written whole; `seeks`: its muxer goes back (MP4), which
/// FFmpeg refuses on a pipe.
pub fn whole(name: &str, seeks: bool) -> Result<Staged> {
    if seeks && pipe(name) {
        bail!("{name}: the mp4 muxer does not support non seekable output: write a file, or -f matroska");
    }
    if direct(name) {
        Staged::through(name)
    } else {
        Staged::new(name)
    }
}

/// The system's words without Rust's "(os error 2)".
fn reason(e: &std::io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_string()
}

/// The job has succeeded: put `outputs` and the side files in their places. All of them are
/// checked before the first is renamed.
pub fn commit(outputs: Vec<Staged>) -> Result<()> {
    let side = JOB.with(|j| std::mem::take(&mut j.borrow_mut().side));
    let mut all: Vec<Staged> = outputs.into_iter().chain(side).collect();
    let overwrite = JOB.with(|j| j.borrow().overwrite == Some(true));
    for s in &all {
        refuse_input(&s.name)?;
        if !s.through && !overwrite && s.dest.symlink_metadata().is_ok() {
            bail!("File '{}' already exists. Exiting.", s.name);
        }
    }
    // A buffered pipe or device can still fail on the final flush.
    all.sort_by_key(|s| !s.through);
    all.into_iter().try_for_each(|s| s.commit(overwrite))
}

/// Stage a final report at its already reserved destination. For a pipe, wait
/// until every report has been successfully prepared before streaming it.
pub fn report(name: &str, text: &str) -> Result<()> {
    let s = whole(name, false)?;
    std::fs::write(s.path(), text).map_err(|e| anyhow!("{name}: {}", reason(&e)))?;
    JOB.with(|j| j.borrow_mut().side.push(s));
    Ok(())
}

/// The writer of a file a filter was told to write (`stats_file=`, `file=`): staged with the
/// job's outputs. An error when it is one of the inputs.
pub fn side_file(name: &str) -> Result<Box<dyn Write + Send>> {
    reserve(name)?;
    if direct(name) {
        return open_direct(name);
    }
    let s = Staged::new(name)?;
    let f = std::fs::File::create(s.path()).map_err(|e| anyhow!("{name}: {}", reason(&e)))?;
    JOB.with(|j| j.borrow_mut().side.push(s));
    Ok(Box::new(std::io::BufWriter::new(f)))
}

/// An error that names the temporary file says the name the user gave instead.
pub fn user_names(e: anyhow::Error, staged: &[Staged]) -> anyhow::Error {
    let text = format!("{e:#}");
    let mut t = text.clone();
    for s in staged {
        t = t.replace(&*s.tmp.to_string_lossy(), &s.name);
    }
    match (t == text, e.downcast_ref::<super::args::Unsupported>()) {
        (true, _) => e,
        (_, Some(_)) => super::args::unsupported(t),
        _ => anyhow!("{t}"),
    }
}

/// A file's name for the user: standard input is kept in a temporary one.
pub fn shown(path: &str) -> &str {
    match Path::new(path).file_name().and_then(|f| f.to_str()) {
        Some(f) if f.starts_with(".stdin.") && f.contains(".retina-") => "pipe:",
        _ => path,
    }
}

/// The files that must go if the process is stopped.
static PENDING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn pending<T>(f: impl FnOnce(&mut BTreeSet<PathBuf>) -> T) -> T {
    f(&mut PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Remove the unfinished files when the process is interrupted (Ctrl-C, `timeout`), then die of
/// the same signal. SIGKILL leaves them: `.NAME.retina-PID-N.EXT`.
#[cfg(unix)]
pub fn clean_on_signals() {
    static PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
    extern "C" fn handler(sig: libc::c_int) {
        let b = [sig as u8];
        // SAFETY: write(2) may be called from a signal handler.
        unsafe { libc::write(PIPE.load(Ordering::Relaxed), b.as_ptr() as *const _, 1) };
    }
    let mut fd = [0i32; 2];
    // SAFETY: plain libc calls; the handler only calls write(2) on the pipe made here.
    unsafe {
        if libc::pipe(fd.as_mut_ptr()) != 0 {
            return;
        }
        for f in fd {
            libc::fcntl(f, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        PIPE.store(fd[1], Ordering::Relaxed);
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // A signal the parent ignores (nohup) stays ignored.
            if libc::signal(s, handler as extern "C" fn(libc::c_int) as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(s, libc::SIG_IGN);
            }
        }
    }
    let read = fd[0];
    let _ = std::thread::Builder::new().name("signals".into()).stack_size(64 << 10).spawn(move || {
        let mut b = [0u8];
        // SAFETY: `read` is open for the life of the process.
        while unsafe { libc::read(read, b.as_mut_ptr() as *mut _, 1) } != 1 {}
        // The lock is kept: no new file is made from here on.
        pending(|p| {
            p.iter().for_each(|f| drop(std::fs::remove_file(f)));
            // SAFETY: the default action of the signal that came ends the process.
            unsafe {
                libc::signal(b[0] as i32, libc::SIG_DFL);
                libc::kill(libc::getpid(), b[0] as i32);
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
    });
}

#[cfg(not(unix))]
pub fn clean_on_signals() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staged_file_replaces_on_commit_only() {
        let _scope = begin(&[], Some(true));
        let d = std::env::temp_dir().join(format!("retina-stage-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let name = d.join("a.mp4");
        let name = name.to_str().unwrap();
        std::fs::write(name, b"old").unwrap();
        let s = Staged::new(name).unwrap();
        assert!(s.path().to_str().unwrap().ends_with(".mp4"));
        std::fs::write(s.path(), b"new").unwrap();
        let tmp = s.path().to_path_buf();
        drop(s);
        assert!(!tmp.exists() && std::fs::read(name).unwrap() == b"old");
        let s = Staged::new(name).unwrap();
        std::fs::write(s.path(), b"new").unwrap();
        commit(vec![s]).unwrap();
        assert_eq!(std::fs::read(name).unwrap(), b"new");
        assert!(Staged::new(d.to_str().unwrap()).unwrap_err().to_string().contains("directory"));
        assert!(Staged::new(d.join("no/b.mp4").to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            let link = d.join("link.mp4");
            std::os::unix::fs::symlink("a.mp4", &link).unwrap();
            let s = Staged::new(link.to_str().unwrap()).unwrap();
            std::fs::write(s.path(), b"via link").unwrap();
            commit(vec![s]).unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read(name).unwrap(), b"via link");
            assert!(direct("/dev/null") && direct("/dev/fd/3") && direct("pipe:4") && !direct(name));
            assert!(!direct("/dev/shm/a.mp4") && !direct("/proc/self/cwd/a.mp4") && !direct("/dev/shm"));
        }
        // A long name leaves room for the suffix.
        let long = d.join(format!("{}.wav", "é".repeat(120)));
        commit(vec![Staged::new(long.to_str().unwrap()).unwrap()]).unwrap();
        assert!(long.exists());
        assert_eq!(std::fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.')).count(), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
