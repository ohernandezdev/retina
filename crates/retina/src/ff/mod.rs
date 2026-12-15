//! Retina's FFmpeg-compatible command line: `retina [ffmpeg options]` and `retina probe
//! [ffprobe options]`. FFmpeg's names and syntax on Retina's own demuxers, decoders, filters
//! and encoders, without linking, loading or running FFmpeg.
//!
//! - [`args`]: the `ffmpeg` argv; [`graph`]: filtergraph grammar; [`expr`]: expressions;
//! - [`filter`]: frames, pads and the filter contract; [`registry`] + [`filters`]: the filters;
//! - [`input`] / [`output`]: demuxing, decoding, encoding, muxing; [`run`]: the executor;
//! - [`probe`]: the `ffprobe` subset.

pub mod aac;
pub mod args;
pub mod audio_out;
pub mod caps;
pub mod expr;
pub mod filter;
pub mod filters;
pub mod graph;
pub mod input;
pub mod options;
pub mod output;
pub mod pixfmt;
pub mod probe;
pub mod registry;
pub mod run;
pub mod scale;
pub mod scaler_cr;
pub mod scaler_design;
pub mod select;
pub mod stage;

/// Whether an argv (without the program name) is an FFmpeg-style command: it starts with an
/// option other than retina's own `--help`/`--version`.
pub fn is_ffmpeg_argv(argv: &[String]) -> bool {
    if argv.get(1).is_some_and(|a| a.split_once('=').is_some_and(|(topic, _)| matches!(topic, "filter" | "encoder" | "muxer" | "demuxer" | "bsf")))
        && matches!(argv[0].as_str(), "-h" | "-help" | "--help")
    {
        return true;
    }
    match argv.first() {
        // FFmpeg options have one dash; `--help`, `--version` and other `--` flags are retina's.
        Some(a) => a.starts_with('-') && !a.starts_with("--") && !matches!(a.as_str(), "-h" | "-V"),
        None => false,
    }
}
