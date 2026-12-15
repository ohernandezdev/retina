//! What tools learn from `ffmpeg -version`, `-encoders`, `-demuxers` and `-muxers`, and the input
//! whitelists they pass back (`-protocol_whitelist`, `-format_whitelist`).
//!
//! Render engines that drive ffmpeg (HyperFrames, for one) read these listings to choose an
//! encoder and to build a format whitelist for every input; the listings name only what Retina
//! reads and writes, under FFmpeg's names.

use anyhow::Result;

/// The FFmpeg release whose command line and behaviour Retina follows (its compat oracle).
pub const FFMPEG_COMPAT: &str = "8.0";

/// First line of `-version`: FFmpeg's shape (`<tool> version <n>`), so version parsers read the
/// release Retina follows; the rest says what it is.
pub fn version_banner(tool: &str) -> String {
    format!(
        "{tool} version {FFMPEG_COMPAT}-retina-{v} (Retina {v}: an FFmpeg-compatible command line; does not link or call FFmpeg)\n\
         built with Rust\n\
         configuration: retina\n",
        v = env!("CARGO_PKG_VERSION")
    )
}

/// (kind, name, description) of every encoder name Retina accepts.
const ENCODERS: &[(char, &str, &str)] = &[
    ('V', "libx264", "H.264 (OpenH264, not x264) (codec h264)"),
    ('V', "libopenh264", "H.264 (OpenH264) (codec h264)"),
    #[cfg(retina_libvpx)]
    ('V', "libvpx", "VP8 (codec vp8)"),
    #[cfg(retina_libvpx)]
    ('V', "libvpx-vp9", "VP9 (codec vp9)"),
    ('V', "png", "PNG (Portable Network Graphics) image"),
    ('V', "mjpeg", "MJPEG (Motion JPEG)"),
    ('V', "ppm", "PPM image"),
    ('V', "bmp", "BMP (Windows and OS/2 bitmap)"),
    ('V', "gif", "GIF (Graphics Interchange Format)"),
    ('V', "libwebp", "WebP image (codec webp)"),
    ('V', "libwebp_anim", "WebP animation (codec webp)"),
    ('V', "rawvideo", "raw video"),
    ('A', "aac", "AAC (Advanced Audio Coding)"),
    ('A', "libopus", "Opus (codec opus)"),
    ('A', "flac", "FLAC (Free Lossless Audio Codec)"),
    ('A', "pcm_u8", "PCM unsigned 8-bit"),
    ('A', "pcm_s16le", "PCM signed 16-bit little-endian"),
    ('A', "pcm_s24le", "PCM signed 24-bit little-endian"),
    ('A', "pcm_s32le", "PCM signed 32-bit little-endian"),
    ('A', "pcm_f64le", "PCM 64-bit floating point little-endian"),
    ('A', "pcm_f32le", "PCM 32-bit floating point little-endian"),
];

/// FFmpeg demuxer names (aliases comma-joined, as FFmpeg prints them) for what Retina reads.
const DEMUXERS: &[(&str, &str)] = &[
    ("concat", "Virtual concatenation script"),
    ("flac", "raw FLAC"),
    ("image2", "image2 sequence"),
    ("image2pipe", "piped image2 sequence"),
    ("jpeg_pipe", "piped jpeg sequence"),
    ("lavfi", "Libavfilter virtual input device"),
    ("matroska,webm", "Matroska / WebM"),
    ("mov,mp4,m4a,3gp,3g2,mj2", "QuickTime / MOV"),
    ("mp3", "MP2/3 (MPEG audio layer 2/3)"),
    ("ogg", "Ogg"),
    ("png_pipe", "piped png sequence"),
    ("rawvideo", "raw video"),
    ("wav", "WAV / WAVE (Waveform Audio)"),
];

/// FFmpeg muxer names for what Retina writes.
const MUXERS: &[(&str, &str)] = &[
    ("adts", "ADTS AAC"),
    ("flac", "raw FLAC"),
    ("framemd5", "Per-frame MD5 testing"),
    ("gif", "CompuServe Graphics Interchange Format (GIF)"),
    ("image2", "image2 sequence"),
    ("image2pipe", "piped image2 sequence"),
    ("mjpeg", "raw MJPEG video"),
    ("ipod", "iPod H.264 MP4 (MPEG-4 Part 14)"),
    ("matroska", "Matroska"),
    ("md5", "MD5 testing"),
    ("mov", "QuickTime / MOV"),
    ("mp4", "MP4 (MPEG-4 Part 14)"),
    ("null", "raw null video"),
    ("nut", "NUT"),
    ("ogg", "Ogg"),
    ("opus", "Ogg Opus"),
    ("rawvideo", "raw video"),
    ("u8", "PCM unsigned 8-bit"),
    ("s16le", "PCM signed 16-bit little-endian"),
    ("s24le", "PCM signed 24-bit little-endian"),
    ("s32le", "PCM signed 32-bit little-endian"),
    ("f32le", "PCM 32-bit floating point little-endian"),
    ("f64le", "PCM 64-bit floating point little-endian"),
    ("wav", "WAV / WAVE (Waveform Audio)"),
    ("webm", "WebM"),
    ("webp", "WebP"),
];

pub fn encoders() -> String {
    let mut s = String::from(
        "Encoders:\n V..... = Video\n A..... = Audio\n S..... = Subtitle\n .F.... = Frame-level multithreading\n ..S... = Slice-level multithreading\n ...X.. = Codec is experimental\n ....B. = Supports draw_horiz_band\n .....D = Supports direct rendering method 1\n ------\n",
    );
    for (k, n, d) in ENCODERS {
        s.push_str(&format!(" {k}..... {n:<20} {d}\n"));
    }
    s
}

fn formats(title: &str, rows: &[(&str, &str)], flag: &str) -> String {
    let mut s = format!("{title}:\n D. = Demuxing supported\n .E = Muxing supported\n ---\n");
    for (n, d) in rows {
        s.push_str(&format!(" {flag} {n:<15} {d}\n"));
    }
    s
}

pub fn demuxers() -> String {
    formats("File formats", DEMUXERS, "D ")
}

pub fn muxers() -> String {
    formats("File formats", MUXERS, " E")
}

/// The listing an information option asks for (`-version`, `-encoders`, ...), if `argv` is one.
pub fn listing(tool: &str, argv: &[String]) -> Option<String> {
    let mut args = argv.iter();
    let opt = loop {
        let arg = args.next()?;
        match arg.as_str() {
            "-hide_banner" | "-nostdin" | "-y" | "-n" => continue,
            "-v" | "-loglevel" => {
                super::args::level_of(args.next()?).ok()?;
            }
            _ => break arg,
        }
    };
    Some(match opt.as_str() {
        "-version" | "--version" => version_banner(tool),
        "-encoders" => encoders(),
        "-demuxers" => demuxers(),
        "-muxers" => muxers(),
        "-h" | "-help" | "--help" | "-?" => {
            return Some(help(tool, args.next().map_or("", String::as_str)));
        }
        "-formats" => {
            let mut rows: Vec<(String, &str, bool, bool)> = vec![];
            for (n, d) in DEMUXERS {
                rows.push((n.to_string(), d, true, MUXERS.iter().any(|(m, _)| m == n)));
            }
            for (n, d) in MUXERS {
                if !DEMUXERS.iter().any(|(m, _)| m == n) {
                    rows.push((n.to_string(), d, false, true));
                }
            }
            rows.sort();
            let mut s = String::from("File formats:\n D. = Demuxing supported\n .E = Muxing supported\n ---\n");
            for (n, d, de, mu) in rows {
                s.push_str(&format!(" {}{} {n:<15} {d}\n", if de { 'D' } else { ' ' }, if mu { 'E' } else { ' ' }));
            }
            s
        }
        _ => return None,
    })
}

/// `-h <topic>`: what FFmpeg prints for a topic Retina has (an encoder, a filter), and its
/// "unknown" line for one it has not (Retina has no bitstream filters). Tools probe features this
/// way (HyperFrames: `-h bsf=setts`), so an absent one must read as absent, with exit code 0.
pub fn help(tool: &str, topic: &str) -> String {
    let (kind, name) = topic.split_once('=').unwrap_or((topic, ""));
    match kind {
        "bsf" => {
            eprintln!("Unknown bit stream filter '{name}'.");
            String::new()
        }
        "encoder" => match ENCODERS.iter().find(|(_, n, _)| *n == name) {
            Some((k, n, d)) => format!(
                "Encoder {n} [{d}]:
    General capabilities: threads
    {} encoder of Retina
",
                if *k == 'V' { "Video" } else { "Audio" }
            ),
            None => {
                eprintln!("Codec '{name}' is not recognized by FFmpeg.");
                String::new()
            }
        },
        "demuxer" => match DEMUXERS.iter().find(|(n, _)| n.split(',').any(|a| a == name)) {
            Some((n, d)) => format!(
                "Demuxer {n} [{d}]:
"
            ),
            None => {
                eprintln!("Unknown format '{name}'.");
                String::new()
            }
        },
        "muxer" => match MUXERS.iter().find(|(n, _)| *n == name) {
            Some((n, d)) => format!(
                "Muxer {n} [{d}]:
"
            ),
            None => {
                eprintln!("Unknown format '{name}'.");
                String::new()
            }
        },
        "filter" => {
            if super::registry::listing().lines().any(|l| l.split_whitespace().nth(1) == Some(name) || l.split_whitespace().next() == Some(name)) {
                format!(
                    "Filter {name}
    (see `retina -filters`)
"
                )
            } else {
                eprintln!("Unknown filter '{name}'.");
                String::new()
            }
        }
        _ => format!(
            "usage: {tool} [options] [[infile options] -i infile]... {{[outfile options] outfile}}...
(Retina {}: an FFmpeg-compatible command line; does not link or call FFmpeg. `retina -filters` lists the filters.)
",
            env!("CARGO_PKG_VERSION")
        ),
    }
}

/// `-protocol_whitelist`: Retina reads local files and pipes only, so a list must allow the one
/// the input needs (FFmpeg: "Protocol 'file' not on whitelist").
pub fn check_protocols(list: Option<&str>, path: &str) -> Result<()> {
    let Some(list) = list else { return Ok(()) };
    let proto = if path == "-" || path.starts_with("pipe:") { "pipe" } else { "file" };
    if list.split(',').any(|p| p.trim() == proto) {
        Ok(())
    } else {
        anyhow::bail!("Protocol '{proto}' not on whitelist '{list}'!\n{path}: Invalid argument")
    }
}

/// `-format_whitelist`: the input's demuxer (any of its aliases) must be listed.
pub fn check_format(list: Option<&str>, demuxer: &str, path: &str) -> Result<()> {
    let Some(list) = list else { return Ok(()) };
    let allowed: Vec<&str> = list.split(',').map(str::trim).collect();
    if demuxer.split(',').any(|n| allowed.contains(&n)) {
        Ok(())
    } else {
        anyhow::bail!("Format {demuxer} is not on the format whitelist ({list}).\n{path}: Invalid data found when processing input")
    }
}

/// FFmpeg's demuxer name for a file Retina reads (by what it found inside, else its name).
pub fn demuxer_of_ext(path: &str) -> &'static str {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "wav" => "wav",
        "mp3" => "mp3",
        "flac" => "flac",
        "ogg" | "opus" | "oga" => "ogg",
        "png" => "png_pipe,image2",
        "jpg" | "jpeg" => "jpeg_pipe,image2",
        _ => "image2",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parses_like_ffmpeg() {
        let b = version_banner("ffmpeg");
        let first = b.lines().next().unwrap();
        assert!(first.starts_with("ffmpeg version 8.0-retina-"));
    }

    #[test]
    fn demuxer_rows_have_ffmpeg_shape() {
        // The shape tools parse: " D  name   description" (HyperFrames: /^ D[E ]() (\S+)/).
        let d = demuxers();
        assert!(d.lines().any(|l| l.starts_with(" D  mov,mp4,m4a,3gp,3g2,mj2 ")));
        assert!(d.lines().any(|l| l.starts_with(" D  matroska,webm ")));
    }

    #[test]
    fn whitelists() {
        assert!(check_format(Some("mov,matroska"), "matroska,webm", "a.webm").is_ok());
        assert!(check_format(Some("wav"), "matroska,webm", "a.webm").is_err());
        assert!(check_protocols(Some("file"), "a.mp4").is_ok());
        assert!(check_protocols(Some("file"), "-").is_err());
        assert!(check_protocols(Some("file,pipe"), "-").is_ok());
    }
}
