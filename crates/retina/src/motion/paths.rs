//! Local file references in a motion session: relative paths that stay inside the session
//! directory, resolved without following anything out of it. Nothing here downloads, executes or
//! writes a file.

use std::path::{Component, Path, PathBuf};

/// Longest reference accepted, in bytes.
pub const MAX_REF_LEN: usize = 1024;

/// Why a reference was refused: an issue code and a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefError {
    pub code: &'static str,
    pub message: String,
}

fn refuse(code: &'static str, message: String) -> RefError {
    RefError { code, message }
}

/// Checks the spelling of a reference: relative, `/`-separated, no `..`, no scheme or drive.
/// Returns the reference as path components.
pub fn check_spelling(raw: &str) -> Result<PathBuf, RefError> {
    if raw.is_empty() {
        return Err(refuse("path_empty", "the reference is empty".into()));
    }
    if raw.len() > MAX_REF_LEN {
        return Err(refuse("path_too_long", format!("the reference is longer than {MAX_REF_LEN} bytes")));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(refuse("path_control_character", "the reference contains a control character".into()));
    }
    // A colon is a URL scheme (`https:`, `file:`, `data:`) or a Windows drive (`C:`): local
    // relative references never need one.
    if raw.contains(':') {
        return Err(refuse("path_scheme", format!("`{raw}` is not a local relative path: URLs and drive letters are refused (nothing is downloaded)")));
    }
    if raw.contains('\\') {
        return Err(refuse("path_backslash", format!("`{raw}` uses `\\`: write relative paths with `/`")));
    }
    if raw.starts_with('/') || raw.starts_with('~') {
        return Err(refuse("path_absolute", format!("`{raw}` is absolute: references must be relative to the session directory")));
    }
    let mut out = PathBuf::new();
    for c in Path::new(raw).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(refuse("path_parent", format!("`{raw}` contains `..`: references must stay inside the session directory")));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(refuse("path_absolute", format!("`{raw}` is absolute: references must be relative to the session directory")));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(refuse("path_empty", format!("`{raw}` names the session directory itself, not a file")));
    }
    Ok(out)
}

/// Resolves `raw` under `base` (the session directory): the file must exist, be a regular file,
/// and its real path (symbolic links followed) must stay inside the real path of `base`.
pub fn resolve_file(base: &Path, raw: &str) -> Result<PathBuf, RefError> {
    let rel = check_spelling(raw)?;
    resolve_checked(base, raw, &rel)
}

/// [`resolve_file`] for a directory (an image sequence's folder).
pub fn resolve_dir(base: &Path, raw: &str) -> Result<PathBuf, RefError> {
    let rel = if raw.is_empty() || raw == "." { PathBuf::new() } else { check_spelling(raw)? };
    let root = std::fs::canonicalize(base).map_err(|e| refuse("path_unreadable", format!("the session directory cannot be read: {e}")))?;
    let real = std::fs::canonicalize(base.join(&rel)).map_err(|e| missing(raw, e))?;
    if !real.starts_with(&root) {
        return Err(escapes(raw));
    }
    if !real.is_dir() {
        return Err(refuse("path_not_directory", format!("`{raw}` is not a directory")));
    }
    Ok(real)
}

fn missing(raw: &str, e: std::io::Error) -> RefError {
    if e.kind() == std::io::ErrorKind::NotFound {
        refuse("path_missing", format!("`{raw}` does not exist in the session directory"))
    } else {
        refuse("path_unreadable", format!("`{raw}` cannot be read: {e}"))
    }
}

fn escapes(raw: &str) -> RefError {
    refuse("path_escapes", format!("`{raw}` leads outside the session directory (through a symbolic link): refused"))
}

fn resolve_checked(base: &Path, raw: &str, rel: &Path) -> Result<PathBuf, RefError> {
    let root = std::fs::canonicalize(base).map_err(|e| refuse("path_unreadable", format!("the session directory cannot be read: {e}")))?;
    let real = std::fs::canonicalize(base.join(rel)).map_err(|e| missing(raw, e))?;
    if !real.starts_with(&root) {
        return Err(escapes(raw));
    }
    let meta = std::fs::metadata(&real).map_err(|e| missing(raw, e))?;
    if !meta.is_file() {
        // A directory, a FIFO (which would block a reader) or a device.
        return Err(refuse("path_not_file", format!("`{raw}` is not a regular file")));
    }
    Ok(real)
}

/// An image sequence reference: a directory part and a file name with one `%d` or `%0Nd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    pub dir: String,
    pub prefix: String,
    pub suffix: String,
    /// Zero-padded width (`%06d` is 6), 0 for `%d`.
    pub width: usize,
}

impl Pattern {
    /// `None` when `raw` has no `%`; an error when it has a `%` that is not one number field
    /// in the file name.
    pub fn parse(raw: &str) -> Result<Option<Pattern>, RefError> {
        if !raw.contains('%') {
            return Ok(None);
        }
        let (dir, name) = match raw.rfind('/') {
            Some(i) => (&raw[..i], &raw[i + 1..]),
            None => ("", raw),
        };
        let bad = || refuse("path_pattern", format!("`{raw}`: an image sequence takes one `%d` or `%0Nd` (N at most 9) in its file name"));
        if dir.contains('%') || name.matches('%').count() != 1 {
            return Err(bad());
        }
        let i = name.find('%').unwrap();
        let rest = &name[i + 1..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let after = &rest[digits.len()..];
        if !after.starts_with('d') {
            return Err(bad());
        }
        let width = if digits.is_empty() {
            0
        } else {
            if !digits.starts_with('0') || digits.len() < 2 {
                return Err(bad());
            }
            digits[1..].parse::<usize>().map_err(|_| bad())?
        };
        if width > 9 {
            return Err(bad());
        }
        // The literal parts are spelled like any reference.
        let probe = format!("{}{}0{}", if dir.is_empty() { String::new() } else { format!("{dir}/") }, &name[..i], &after[1..]);
        check_spelling(&probe)?;
        Ok(Some(Pattern { dir: dir.to_string(), prefix: name[..i].to_string(), suffix: after[1..].to_string(), width }))
    }

    /// The frame number a file name stands for, if it matches.
    pub fn number(&self, name: &str) -> Option<u64> {
        let mid = name.strip_prefix(&self.prefix)?.strip_suffix(&self.suffix)?;
        if mid.is_empty() || mid.len() > 18 || !mid.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if self.width > 0 && mid.len() < self.width {
            return None;
        }
        if self.width > 0 && mid.len() > self.width && mid.starts_with('0') {
            return None;
        }
        if self.width == 0 && mid.len() > 1 && mid.starts_with('0') {
            return None;
        }
        mid.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling() {
        assert!(check_spelling("video.mp4").is_ok());
        assert!(check_spelling("./media/video.mp4").is_ok());
        for (raw, code) in [
            ("", "path_empty"),
            (".", "path_empty"),
            ("/etc/passwd", "path_absolute"),
            ("~/x.mp4", "path_absolute"),
            ("../x.mp4", "path_parent"),
            ("a/../../x.mp4", "path_parent"),
            ("a/../x.mp4", "path_parent"),
            ("https://example.com/a.mp4", "path_scheme"),
            ("file:x.mp4", "path_scheme"),
            ("C:x.mp4", "path_scheme"),
            ("a\\b.mp4", "path_backslash"),
            ("a\nb.mp4", "path_control_character"),
        ] {
            assert_eq!(check_spelling(raw).unwrap_err().code, code, "{raw:?}");
        }
        assert_eq!(check_spelling(&"a".repeat(MAX_REF_LEN + 1)).unwrap_err().code, "path_too_long");
    }

    #[test]
    fn patterns() {
        let p = Pattern::parse("frames/%04d.png").unwrap().unwrap();
        assert_eq!((p.dir.as_str(), p.prefix.as_str(), p.suffix.as_str(), p.width), ("frames", "", ".png", 4));
        assert_eq!(p.number("0012.png"), Some(12));
        assert_eq!(p.number("12.png"), None);
        assert_eq!(p.number("12345.png"), Some(12345));
        assert_eq!(p.number("0012.jpg"), None);
        let q = Pattern::parse("img%d.png").unwrap().unwrap();
        assert_eq!(q.number("img7.png"), Some(7));
        assert_eq!(q.number("img07.png"), None);
        assert!(Pattern::parse("video.mp4").unwrap().is_none());
        for bad in ["%s.png", "%4d.png", "a%d%d.png", "%d/x.png", "../%04d.png", "%010d.png"] {
            assert!(Pattern::parse(bad).is_err(), "{bad}");
        }
    }
}
