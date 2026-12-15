//! The fonts drawtext, subtitles and ass draw with: the bundled Liberation Sans (what "Sans",
//! Arial and Helvetica mean here), a font file, or an installed family by its name. A font that
//! is asked for and not found, or that lacks a character of the text, is an error: never
//! another font or an empty box in silence.

use super::super::args::unsupported;
use super::compose::{sub_font, sub_font_italic};
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub type Face = &'static fontdue::Font;

/// The largest font file read (CJK collections are 10 to 110 MB).
const MAX_FONT: u64 = 256 << 20;

/// Load face `index` of a font file once; it stays for the life of the process.
fn load(path: &Path, index: u32) -> Result<Face> {
    crate::ff::stage::auxiliary(path)?;
    static LOADED: OnceLock<Mutex<HashMap<(PathBuf, u32), Face>>> = OnceLock::new();
    let mut l = LOADED.get_or_init(Default::default).lock().unwrap();
    if let Some(f) = l.get(&(path.to_path_buf(), index)) {
        return Ok(f);
    }
    let bytes = crate::media::read_limited(path, MAX_FONT).map_err(|e| anyhow!("cannot read the font {}: {e}", path.display()))?;
    let settings = fontdue::FontSettings { collection_index: index, ..Default::default() };
    let f = fontdue::Font::from_bytes(bytes, settings).map_err(|e| anyhow!("{} is not a font Retina reads: {e}", path.display()))?;
    let f: Face = Box::leak(Box::new(f));
    l.insert((path.to_path_buf(), index), f);
    Ok(f)
}

/// `fontfile=`.
pub fn file(path: &str) -> Result<Face> {
    load(Path::new(path), 0)
}

/// The families the bundled font stands for: its own name and the ones it was made to replace.
pub fn is_bundled(family: &str) -> bool {
    matches!(family.trim().to_ascii_lowercase().as_str(), "" | "sans" | "sans-serif" | "liberation sans" | "arial" | "helvetica")
}

/// A family's face. `dirs`: looked into before the system's (`fontsdir`).
pub fn find(family: &str, bold: bool, italic: bool, dirs: &[PathBuf]) -> Result<Face> {
    if is_bundled(family) && !bold {
        return Ok(if italic { sub_font_italic() } else { sub_font() });
    }
    let names: &[&str] = if is_bundled(family) { &["liberation sans", "arial", "helvetica"] } else { &[family] };
    let all = installed(dirs);
    for n in names {
        let n = n.trim().to_lowercase();
        if let Some(f) = all.iter().find(|f| f.bold == bold && f.italic == italic && f.families.contains(&n)) {
            return load(&f.path, f.index);
        }
    }
    let style = match (bold, italic) {
        (true, true) => " bold italic",
        (true, _) => " bold",
        (_, true) => " italic",
        _ => "",
    };
    Err(unsupported(format!(
        "the font '{}'{style} is not installed (Retina looks for the family's own name; it has no substitutes): use fontfile= or fontsdir= with a .ttf, or a family that `fc-list : family` shows",
        family.trim()
    )))
}

struct Installed {
    path: PathBuf,
    index: u32,
    families: Vec<String>,
    bold: bool,
    italic: bool,
}

/// The fonts of `dirs` and of the system's font directories.
fn installed(dirs: &[PathBuf]) -> Vec<Installed> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut all: Vec<PathBuf> = dirs.to_vec();
    if cfg!(target_os = "macos") {
        all.extend([home.join("Library/Fonts"), "/Library/Fonts".into(), "/System/Library/Fonts".into()]);
    } else if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").map_or("C:\\Windows".into(), PathBuf::from);
        all.push(root.join("Fonts"));
        all.extend(std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Microsoft\\Windows\\Fonts")));
    } else {
        all.extend([home.join(".local/share/fonts"), home.join(".fonts"), "/usr/local/share/fonts".into(), "/usr/share/fonts".into()]);
    }
    let mut out = vec![];
    let mut seen = 0;
    while let Some(d) = (!all.is_empty()).then(|| all.remove(0)) {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            seen += 1;
            if seen > 50_000 {
                return out;
            }
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if p.is_dir() {
                all.push(p);
            } else if matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
                out.extend(names_of(&p));
            }
        }
    }
    out
}

/// The faces of a font file, from its `name` and `OS/2` tables only.
fn names_of(path: &Path) -> Vec<Installed> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return vec![] };
    let mut at = |pos: u64, n: usize| -> Option<Vec<u8>> {
        let mut b = vec![0; n.min(1 << 20)];
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut b).ok()?;
        Some(b)
    };
    let be = |b: &[u8], p: usize, n: usize| b.get(p..p + n).map_or(0, |x| x.iter().fold(0u64, |v, &c| v << 8 | c as u64));
    let Some(head) = at(0, 12) else { return vec![] };
    let starts: Vec<u64> = if &head[..4] == b"ttcf" {
        let n = be(&head, 8, 4).min(64) as usize;
        at(12, n * 4).map(|b| (0..n).map(|i| be(&b, i * 4, 4)).collect()).unwrap_or_default()
    } else {
        vec![0]
    };
    let mut out = vec![];
    for (index, start) in starts.into_iter().enumerate() {
        let face = (|| {
            let n = be(&at(start, 12)?, 4, 2) as usize;
            let dir = at(start + 12, n * 16)?;
            let table = |tag: &[u8; 4]| dir.chunks_exact(16).find(|e| &e[..4] == tag).map(|e| (be(e, 8, 4), be(e, 12, 4) as usize));
            let (p, len) = table(b"name")?;
            let name = at(p, len)?;
            let strings = be(&name, 4, 2) as usize;
            let mut families = vec![];
            for i in 0..be(&name, 2, 2) as usize {
                let r = 6 + i * 12;
                let (platform, id) = (be(&name, r, 2), be(&name, r + 6, 2));
                // The family, and the typographic family.
                if !matches!(id, 1 | 16) {
                    continue;
                }
                let s = strings + be(&name, r + 10, 2) as usize;
                let Some(b) = name.get(s..s + be(&name, r + 8, 2) as usize) else { continue };
                let text: String = if platform == 1 {
                    b.iter().map(|&c| c as char).collect()
                } else {
                    String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>())
                };
                families.push(text.trim().to_lowercase());
            }
            let (p, len) = table(b"OS/2")?;
            let os2 = at(p, len.min(78))?;
            // fsSelection: bit 0 italic, bit 5 bold; the weight tells Light or Black from Regular.
            let (sel, weight) = (be(&os2, 62, 2), be(&os2, 4, 2));
            let (bold, regular) = (weight == 700, (300 < weight && weight < 600) || weight == 0);
            (bold || regular).then(|| Installed { path: path.to_path_buf(), index: index as u32, families, bold, italic: sel & 1 != 0 })
        })();
        out.extend(face);
    }
    out
}

/// An error when `text` has a character that `face` cannot draw as it is meant; `whose` says
/// where the text comes from.
pub fn check(text: &str, faces: &[Face], name: &str, whose: &str) -> Result<()> {
    let Some(c) = text.chars().find(|&c| !crate::edit::simple(c) || !(c.is_whitespace() || faces.iter().all(|f| f.lookup_glyph_index(c) != 0))) else {
        return Ok(());
    };
    let what = format!("{whose} has the character {c} (U+{:04X})", c as u32);
    if !crate::edit::simple(c) {
        return Err(unsupported(format!(
            "{what}, which needs shaping (right-to-left text, or marks placed on their letters): Retina draws each character on its own, left to right"
        )));
    }
    Err(unsupported(format!("{what}, which the font {name} does not have: it would be an empty box; choose a font that has it (drawtext: fontfile= or font=; subtitles: force_style='FontName=...' or fontsdir=)")))
}

/// `charenc=`, and what a subtitle file holds: UTF-8, or Latin-1 when that is said.
pub fn text_of(bytes: &[u8], charenc: Option<&str>) -> Result<String> {
    match charenc.map(|c| c.to_ascii_lowercase()).as_deref() {
        None | Some("utf-8" | "utf8") => String::from_utf8(bytes.to_vec())
            .map_err(|_| anyhow!("the text is not UTF-8: say its encoding with charenc= (latin1 or windows-1252), or convert the file")),
        Some(c @ ("latin1" | "latin-1" | "iso-8859-1" | "iso8859-1" | "windows-1252" | "cp1252")) => {
            // The C1 range is where the two differ.
            const CP: [char; 32] = [
                '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—',
                '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
            ];
            let windows = c.contains("1252");
            Ok(bytes.iter().map(|&b| if windows && (0x80..0xA0).contains(&b) { CP[b as usize - 0x80] } else { b as char }).collect())
        }
        Some(c) => Err(unsupported(format!("charenc={c} is not supported (UTF-8, latin1 and windows-1252 are)"))),
    }
}

/// `s` as it is drawn: without zero-width and direction marks, soft hyphens and controls, which
/// many fonts have a visible glyph for.
pub fn visible(s: &str) -> String {
    s.chars().filter(|&c| !crate::edit::invisible(c)).collect()
}

/// `fontsdir=`.
pub fn dirs(o: &super::Opts) -> Result<Vec<PathBuf>> {
    match o.get("fontsdir") {
        None => Ok(vec![]),
        Some(d) if Path::new(d).is_dir() => Ok(vec![d.into()]),
        Some(d) => bail!("fontsdir {d}: no such directory"),
    }
}
