//! The filter registry. Each family module exports `pub static FILTERS: &[FilterDef]`; list it
//! in [`families`] and its filters become available to `-vf`, `-af` and `-filter_complex`.

use super::filter::FilterDef;

/// Every family of filters, in lookup order.
pub fn families() -> Vec<&'static [FilterDef]> {
    vec![
        super::filters::video::FILTERS,
        super::filters::detect::FILTERS,
        super::filters::audio::FILTERS,
        super::filters::ebur128::FILTERS,
        super::filters::palette::FILTERS,
        super::filters::afx::FILTERS,
        super::filters::encode::FILTERS,
        super::filters::quality::FILTERS,
        super::filters::compose::FILTERS,
        super::filters::fade::FILTERS,
    ]
}

pub fn find(name: &str) -> Option<&'static FilterDef> {
    families().into_iter().flat_map(|f| f.iter()).find(|d| d.name == name)
}

/// Names of all registered filters, sorted, for error messages and `-filters`.
pub fn names() -> Vec<&'static str> {
    let mut v: Vec<&str> = families().into_iter().flat_map(|f| f.iter()).map(|d| d.name).collect();
    v.sort_unstable();
    v
}

/// `retina -filters`: one line per filter.
pub fn listing() -> String {
    let mut defs: Vec<&FilterDef> = families().into_iter().flat_map(|f| f.iter()).collect();
    defs.sort_by_key(|d| d.name);
    let mut s = String::from("Filters (FFmpeg names and options; see `retina -h filter=NAME`):\n");
    for d in defs {
        s.push_str(&format!(" {:<16} {:<8} {}\n", d.name, d.pads, d.help));
    }
    s
}

/// Filter options that Retina accepts and has nothing to do for: filter, option, why the output
/// is the same. An option that is neither here nor read by its filter stops the command with
/// exit 69.
pub const NO_EFFECT: &[(&str, &str, &str)] = &[
    ("concat", "unsafe", "segments of other sizes are refused either way"),
    ("cropdetect", "high", "read by mode=mvedges only, which is refused"),
    ("cropdetect", "low", "read by mode=mvedges only, which is refused"),
    ("cropdetect", "mv_threshold", "read by mode=mvedges only, which is refused"),
    ("ebur128", "gauge", "about the meter's picture (video=1), which is refused"),
    ("ebur128", "meter", "about the meter's picture (video=1), which is refused"),
    ("ebur128", "scale", "about the meter's picture (video=1), which is refused"),
    ("ebur128", "size", "about the meter's picture (video=1), which is refused"),
    ("ebur128", "target", "about the meter's picture (video=1), which is refused"),
    ("palettegen", "transparency_color", "the colour of the transparent entry is never seen"),
    ("scale_cuda", "passthrough", "frames that keep their size pass unchanged either way"),
    ("scale_npp", "passthrough", "frames that keep their size pass unchanged either way"),
    ("scale_vaapi", "passthrough", "frames that keep their size pass unchanged either way"),
    ("hwupload", "derive_device", "there is no device: filters run on the CPU"),
    ("hwupload", "extra_hw_frames", "there is no device: filters run on the CPU"),
    ("hwupload_cuda", "device", "there is no device: filters run on the CPU"),
    ("volume", "replaygain_preamp", "read with replaygain=track or album only, which are refused"),
    ("volume", "replaygain_noclip", "read with replaygain=track or album only, which are refused"),
];

/// The range of each numeric option, as `ffmpeg -h filter=NAME` states it (FFmpeg 8.0.1): a
/// plain number outside it is an error, as there.
const RANGES: &[(&str, &str, f64, f64)] = &[
    ("acrossfade", "nb_samples", 1.0, 214748000.0),
    ("acrossfade", "ns", 1.0, 214748000.0),
    ("acrossfade", "curve1", -1.0, 22.0),
    ("acrossfade", "c1", -1.0, 22.0),
    ("acrossfade", "curve2", -1.0, 22.0),
    ("acrossfade", "c2", -1.0, 22.0),
    ("afade", "type", 0.0, 1.0),
    ("afade", "t", 0.0, 1.0),
    ("afade", "start_sample", 0.0, f64::INFINITY),
    ("afade", "ss", 0.0, f64::INFINITY),
    ("afade", "nb_samples", 1.0, f64::INFINITY),
    ("afade", "ns", 1.0, f64::INFINITY),
    ("afade", "curve", -1.0, 22.0),
    ("afade", "c", -1.0, 22.0),
    ("afade", "silence", 0.0, 1.0),
    ("afade", "unity", 0.0, 1.0),
    ("allpass", "frequency", 0.0, 999999.0),
    ("allpass", "f", 0.0, 999999.0),
    ("allpass", "width_type", 1.0, 5.0),
    ("allpass", "t", 1.0, 5.0),
    ("allpass", "width", 0.0, 99999.0),
    ("allpass", "w", 0.0, 99999.0),
    ("allpass", "mix", 0.0, 1.0),
    ("allpass", "m", 0.0, 1.0),
    ("allpass", "transform", 0.0, 6.0),
    ("allpass", "a", 0.0, 6.0),
    ("allpass", "precision", -1.0, 3.0),
    ("allpass", "r", -1.0, 3.0),
    ("amerge", "inputs", 1.0, 64.0),
    ("ametadata", "mode", 0.0, 4.0),
    ("ametadata", "function", 0.0, 6.0),
    ("amix", "inputs", 1.0, 32767.0),
    ("amix", "duration", 0.0, 2.0),
    ("amix", "dropout_transition", 0.0, f64::INFINITY),
    ("anullsrc", "sample_rate", 1.0, f64::INFINITY),
    ("anullsrc", "r", 1.0, f64::INFINITY),
    ("anullsrc", "nb_samples", 1.0, 65535.0),
    ("anullsrc", "n", 1.0, 65535.0),
    ("apad", "packet_size", 0.0, f64::INFINITY),
    ("apad", "pad_len", -1.0, f64::INFINITY),
    ("apad", "whole_len", -1.0, f64::INFINITY),
    ("aresample", "sample_rate", 0.0, f64::INFINITY),
    ("aresample", "osr", 0.0, f64::INFINITY),
    ("aresample", "out_sample_rate", 0.0, f64::INFINITY),
    ("aresample", "dither_method", 0.0, 71.0),
    ("aresample", "filter_size", 0.0, f64::INFINITY),
    ("aresample", "phase_shift", 0.0, 24.0),
    ("aresample", "cutoff", 0.0, 1.0),
    ("aresample", "resampler", 0.0, 1.0),
    ("aresample", "precision", 15.0, 33.0),
    ("aresample", "min_comp", 0.0, f64::INFINITY),
    ("aresample", "min_hard_comp", 0.0, f64::INFINITY),
    ("aresample", "comp_duration", 0.0, f64::INFINITY),
    ("aresample", "matrix_encoding", 0.0, 6.0),
    ("aresample", "filter_type", 0.0, 2.0),
    ("aresample", "kaiser_beta", 2.0, 16.0),
    ("aselect", "outputs", 1.0, f64::INFINITY),
    ("aselect", "n", 1.0, f64::INFINITY),
    ("asetnsamples", "nb_out_samples", 1.0, f64::INFINITY),
    ("asetnsamples", "n", 1.0, f64::INFINITY),
    ("asplit", "outputs", 1.0, f64::INFINITY),
    ("ass", "shaping", -1.0, 1.0),
    ("astats", "length", 0.0, 10.0),
    ("astats", "reset", 0.0, f64::INFINITY),
    ("atempo", "tempo", 0.5, 100.0),
    ("atrim", "start_sample", -1.0, f64::INFINITY),
    ("atrim", "end_sample", 0.0, f64::INFINITY),
    ("bandpass", "frequency", 0.0, 999999.0),
    ("bandpass", "f", 0.0, 999999.0),
    ("bandpass", "width_type", 1.0, 5.0),
    ("bandpass", "t", 1.0, 5.0),
    ("bandpass", "width", 0.0, 99999.0),
    ("bandpass", "w", 0.0, 99999.0),
    ("bandpass", "mix", 0.0, 1.0),
    ("bandpass", "m", 0.0, 1.0),
    ("bandpass", "transform", 0.0, 6.0),
    ("bandpass", "a", 0.0, 6.0),
    ("bandpass", "precision", -1.0, 3.0),
    ("bandpass", "r", -1.0, 3.0),
    ("bandpass", "blocksize", 0.0, 32768.0),
    ("bandpass", "b", 0.0, 32768.0),
    ("bandreject", "frequency", 0.0, 999999.0),
    ("bandreject", "f", 0.0, 999999.0),
    ("bandreject", "width_type", 1.0, 5.0),
    ("bandreject", "t", 1.0, 5.0),
    ("bandreject", "width", 0.0, 99999.0),
    ("bandreject", "w", 0.0, 99999.0),
    ("bandreject", "mix", 0.0, 1.0),
    ("bandreject", "m", 0.0, 1.0),
    ("bandreject", "transform", 0.0, 6.0),
    ("bandreject", "a", 0.0, 6.0),
    ("bandreject", "precision", -1.0, 3.0),
    ("bandreject", "r", -1.0, 3.0),
    ("bandreject", "blocksize", 0.0, 32768.0),
    ("bandreject", "b", 0.0, 32768.0),
    ("bass", "frequency", 0.0, 999999.0),
    ("bass", "f", 0.0, 999999.0),
    ("bass", "width_type", 1.0, 5.0),
    ("bass", "t", 1.0, 5.0),
    ("bass", "width", 0.0, 99999.0),
    ("bass", "w", 0.0, 99999.0),
    ("bass", "gain", -900.0, 900.0),
    ("bass", "g", -900.0, 900.0),
    ("bass", "poles", 1.0, 2.0),
    ("bass", "p", 1.0, 2.0),
    ("bass", "mix", 0.0, 1.0),
    ("bass", "m", 0.0, 1.0),
    ("bass", "transform", 0.0, 6.0),
    ("bass", "a", 0.0, 6.0),
    ("bass", "precision", -1.0, 3.0),
    ("bass", "r", -1.0, 3.0),
    ("bass", "blocksize", 0.0, 32768.0),
    ("bass", "b", 0.0, 32768.0),
    ("blackdetect", "d", 0.0, f64::INFINITY),
    ("blackdetect", "black_min_duration", 0.0, f64::INFINITY),
    ("blackdetect", "picture_black_ratio_th", 0.0, 1.0),
    ("blackdetect", "pic_th", 0.0, 1.0),
    ("blackdetect", "pixel_black_th", 0.0, 1.0),
    ("blackdetect", "pix_th", 0.0, 1.0),
    ("concat", "n", 1.0, f64::INFINITY),
    ("concat", "v", 0.0, f64::INFINITY),
    ("concat", "a", 0.0, f64::INFINITY),
    ("cropdetect", "limit", 0.0, 65535.0),
    ("cropdetect", "round", 0.0, f64::INFINITY),
    ("cropdetect", "reset", 0.0, f64::INFINITY),
    ("cropdetect", "skip", 0.0, f64::INFINITY),
    ("cropdetect", "reset_count", 0.0, f64::INFINITY),
    ("cropdetect", "max_outliers", 0.0, f64::INFINITY),
    ("cropdetect", "mode", 0.0, 1.0),
    ("cropdetect", "high", 0.0, 1.0),
    ("cropdetect", "low", 0.0, 1.0),
    ("cropdetect", "mv_threshold", 0.0, 100.0),
    ("drawtext", "tabsize", 0.0, f64::INFINITY),
    ("drawtext", "expansion", 0.0, 2.0),
    ("drawtext", "y_align", 0.0, 2.0),
    ("drawtext", "reload", 0.0, f64::INFINITY),
    ("drawtext", "start_number", 0.0, f64::INFINITY),
    ("ebur128", "meter", 9.0, 18.0),
    ("ebur128", "panlaw", -10.0, 0.0),
    ("ebur128", "target", -23.0, 0.0),
    ("ebur128", "gauge", 0.0, 1.0),
    ("ebur128", "scale", 0.0, 1.0),
    ("equalizer", "frequency", 0.0, 999999.0),
    ("equalizer", "f", 0.0, 999999.0),
    ("equalizer", "width_type", 1.0, 5.0),
    ("equalizer", "t", 1.0, 5.0),
    ("equalizer", "width", 0.0, 99999.0),
    ("equalizer", "w", 0.0, 99999.0),
    ("equalizer", "gain", -900.0, 900.0),
    ("equalizer", "g", -900.0, 900.0),
    ("equalizer", "mix", 0.0, 1.0),
    ("equalizer", "m", 0.0, 1.0),
    ("equalizer", "transform", 0.0, 6.0),
    ("equalizer", "a", 0.0, 6.0),
    ("equalizer", "precision", -1.0, 3.0),
    ("equalizer", "r", -1.0, 3.0),
    ("equalizer", "blocksize", 0.0, 32768.0),
    ("equalizer", "b", 0.0, 32768.0),
    ("fade", "type", 0.0, 1.0),
    ("fade", "t", 0.0, 1.0),
    ("fade", "start_frame", 0.0, f64::INFINITY),
    ("fade", "s", 0.0, f64::INFINITY),
    ("fade", "nb_frames", 1.0, f64::INFINITY),
    ("fade", "n", 1.0, f64::INFINITY),
    ("fps", "round", 0.0, 5.0),
    ("fps", "eof_action", 0.0, 1.0),
    ("freezedetect", "n", 0.0, 1.0),
    ("freezedetect", "noise", 0.0, 1.0),
    ("highpass", "frequency", 0.0, 999999.0),
    ("highpass", "f", 0.0, 999999.0),
    ("highpass", "width_type", 1.0, 5.0),
    ("highpass", "t", 1.0, 5.0),
    ("highpass", "width", 0.0, 99999.0),
    ("highpass", "w", 0.0, 99999.0),
    ("highpass", "poles", 1.0, 2.0),
    ("highpass", "p", 1.0, 2.0),
    ("highpass", "mix", 0.0, 1.0),
    ("highpass", "m", 0.0, 1.0),
    ("highpass", "transform", 0.0, 6.0),
    ("highpass", "a", 0.0, 6.0),
    ("highpass", "precision", -1.0, 3.0),
    ("highpass", "r", -1.0, 3.0),
    ("highpass", "blocksize", 0.0, 32768.0),
    ("highpass", "b", 0.0, 32768.0),
    ("highshelf", "frequency", 0.0, 999999.0),
    ("highshelf", "f", 0.0, 999999.0),
    ("highshelf", "width_type", 1.0, 5.0),
    ("highshelf", "t", 1.0, 5.0),
    ("highshelf", "width", 0.0, 99999.0),
    ("highshelf", "w", 0.0, 99999.0),
    ("highshelf", "gain", -900.0, 900.0),
    ("highshelf", "g", -900.0, 900.0),
    ("highshelf", "poles", 1.0, 2.0),
    ("highshelf", "p", 1.0, 2.0),
    ("highshelf", "mix", 0.0, 1.0),
    ("highshelf", "m", 0.0, 1.0),
    ("highshelf", "transform", 0.0, 6.0),
    ("highshelf", "a", 0.0, 6.0),
    ("highshelf", "precision", -1.0, 3.0),
    ("highshelf", "r", -1.0, 3.0),
    ("highshelf", "blocksize", 0.0, 32768.0),
    ("highshelf", "b", 0.0, 32768.0),
    ("hstack", "inputs", 2.0, f64::INFINITY),
    ("hwupload_cuda", "device", 0.0, f64::INFINITY),
    ("loop", "loop", -1.0, f64::INFINITY),
    ("loop", "size", 0.0, 32767.0),
    ("loop", "start", -1.0, f64::INFINITY),
    ("loudnorm", "I", -70.0, -5.0),
    ("loudnorm", "i", -70.0, -5.0),
    ("loudnorm", "LRA", 1.0, 50.0),
    ("loudnorm", "lra", 1.0, 50.0),
    ("loudnorm", "TP", -9.0, 0.0),
    ("loudnorm", "tp", -9.0, 0.0),
    ("loudnorm", "measured_I", -99.0, 0.0),
    ("loudnorm", "measured_i", -99.0, 0.0),
    ("loudnorm", "measured_LRA", 0.0, 99.0),
    ("loudnorm", "measured_lra", 0.0, 99.0),
    ("loudnorm", "measured_TP", -99.0, 99.0),
    ("loudnorm", "measured_tp", -99.0, 99.0),
    ("loudnorm", "measured_thresh", -99.0, 0.0),
    ("loudnorm", "offset", -99.0, 99.0),
    ("loudnorm", "print_format", 0.0, 2.0),
    ("lowpass", "frequency", 0.0, 999999.0),
    ("lowpass", "f", 0.0, 999999.0),
    ("lowpass", "width_type", 1.0, 5.0),
    ("lowpass", "t", 1.0, 5.0),
    ("lowpass", "width", 0.0, 99999.0),
    ("lowpass", "w", 0.0, 99999.0),
    ("lowpass", "poles", 1.0, 2.0),
    ("lowpass", "p", 1.0, 2.0),
    ("lowpass", "mix", 0.0, 1.0),
    ("lowpass", "m", 0.0, 1.0),
    ("lowpass", "transform", 0.0, 6.0),
    ("lowpass", "a", 0.0, 6.0),
    ("lowpass", "precision", -1.0, 3.0),
    ("lowpass", "r", -1.0, 3.0),
    ("lowpass", "blocksize", 0.0, 32768.0),
    ("lowpass", "b", 0.0, 32768.0),
    ("lowshelf", "frequency", 0.0, 999999.0),
    ("lowshelf", "f", 0.0, 999999.0),
    ("lowshelf", "width_type", 1.0, 5.0),
    ("lowshelf", "t", 1.0, 5.0),
    ("lowshelf", "width", 0.0, 99999.0),
    ("lowshelf", "w", 0.0, 99999.0),
    ("lowshelf", "gain", -900.0, 900.0),
    ("lowshelf", "g", -900.0, 900.0),
    ("lowshelf", "poles", 1.0, 2.0),
    ("lowshelf", "p", 1.0, 2.0),
    ("lowshelf", "mix", 0.0, 1.0),
    ("lowshelf", "m", 0.0, 1.0),
    ("lowshelf", "transform", 0.0, 6.0),
    ("lowshelf", "a", 0.0, 6.0),
    ("lowshelf", "precision", -1.0, 3.0),
    ("lowshelf", "r", -1.0, 3.0),
    ("lowshelf", "blocksize", 0.0, 32768.0),
    ("lowshelf", "b", 0.0, 32768.0),
    ("metadata", "mode", 0.0, 4.0),
    ("metadata", "function", 0.0, 6.0),
    ("overlay", "eof_action", 0.0, 2.0),
    ("overlay", "eval", 0.0, 1.0),
    ("overlay", "format", 0.0, 8.0),
    ("overlay", "alpha", 0.0, 1.0),
    ("overlay", "ts_sync_mode", 0.0, 1.0),
    ("pad", "eval", 0.0, 1.0),
    ("palettegen", "max_colors", 2.0, 256.0),
    ("palettegen", "stats_mode", 0.0, 2.0),
    ("paletteuse", "dither", 0.0, 8.0),
    ("paletteuse", "bayer_scale", 0.0, 5.0),
    ("paletteuse", "diff_mode", 0.0, 1.0),
    ("paletteuse", "alpha_threshold", 0.0, 255.0),
    ("psnr", "eof_action", 0.0, 2.0),
    ("scale", "in_color_matrix", -1.0, 17.0),
    ("scale", "out_color_matrix", 0.0, 17.0),
    ("scale", "in_range", 0.0, 2.0),
    ("scale", "out_range", 0.0, 2.0),
    ("scale", "force_original_aspect_ratio", 0.0, 2.0),
    ("scale", "force_divisible_by", 1.0, 256.0),
    ("scale", "eval", 0.0, 1.0),
    ("scale", "sws_dither", 0.0, 5.0),
    ("scale_cuda", "interp_algo", 0.0, 4.0),
    ("scale_cuda", "force_original_aspect_ratio", 0.0, 2.0),
    ("scale_cuda", "force_divisible_by", 1.0, 256.0),
    ("scale_vaapi", "mode", 0.0, 768.0),
    ("scale_vaapi", "out_range", 0.0, 2.0),
    ("scale_vaapi", "force_original_aspect_ratio", 0.0, 2.0),
    ("scale_vaapi", "force_divisible_by", 1.0, 256.0),
    ("scdet", "threshold", 0.0, 100.0),
    ("scdet", "t", 0.0, 100.0),
    ("select", "outputs", 1.0, f64::INFINITY),
    ("select", "n", 1.0, f64::INFINITY),
    ("setdar", "max", 1.0, f64::INFINITY),
    ("setparams", "field_mode", -1.0, 2.0),
    ("setparams", "range", -1.0, 2.0),
    ("setparams", "color_primaries", -1.0, 22.0),
    ("setparams", "color_trc", -1.0, 18.0),
    ("setparams", "colorspace", -1.0, 17.0),
    ("setparams", "chroma_location", -1.0, 6.0),
    ("setsar", "max", 1.0, f64::INFINITY),
    ("showwavespic", "scale", 0.0, 3.0),
    ("showwavespic", "draw", 0.0, 1.0),
    ("showwavespic", "filter", 0.0, 1.0),
    ("sidechaincompress", "level_in", 0.015625, 64.0),
    ("sidechaincompress", "mode", 0.0, 1.0),
    ("sidechaincompress", "threshold", 0.000976563, 1.0),
    ("sidechaincompress", "ratio", 1.0, 20.0),
    ("sidechaincompress", "attack", 0.01, 2000.0),
    ("sidechaincompress", "release", 0.01, 9000.0),
    ("sidechaincompress", "makeup", 1.0, 64.0),
    ("sidechaincompress", "knee", 1.0, 8.0),
    ("sidechaincompress", "link", 0.0, 1.0),
    ("sidechaincompress", "detection", 0.0, 1.0),
    ("sidechaincompress", "level_sc", 0.015625, 64.0),
    ("sidechaincompress", "mix", 0.0, 1.0),
    ("silencedetect", "n", 0.0, f64::INFINITY),
    ("silencedetect", "noise", 0.0, f64::INFINITY),
    ("split", "outputs", 1.0, f64::INFINITY),
    ("ssim", "eof_action", 0.0, 2.0),
    ("subtitles", "stream_index", -1.0, f64::INFINITY),
    ("subtitles", "si", -1.0, f64::INFINITY),
    ("thumbnail", "n", 2.0, f64::INFINITY),
    ("tpad", "start", 0.0, f64::INFINITY),
    ("tpad", "stop", -1.0, f64::INFINITY),
    ("tpad", "start_mode", 0.0, 1.0),
    ("tpad", "stop_mode", 0.0, 1.0),
    ("transpose", "dir", 0.0, 7.0),
    ("transpose", "passthrough", 0.0, f64::INFINITY),
    ("treble", "frequency", 0.0, 999999.0),
    ("treble", "f", 0.0, 999999.0),
    ("treble", "width_type", 1.0, 5.0),
    ("treble", "t", 1.0, 5.0),
    ("treble", "width", 0.0, 99999.0),
    ("treble", "w", 0.0, 99999.0),
    ("treble", "gain", -900.0, 900.0),
    ("treble", "g", -900.0, 900.0),
    ("treble", "poles", 1.0, 2.0),
    ("treble", "p", 1.0, 2.0),
    ("treble", "mix", 0.0, 1.0),
    ("treble", "m", 0.0, 1.0),
    ("treble", "transform", 0.0, 6.0),
    ("treble", "a", 0.0, 6.0),
    ("treble", "precision", -1.0, 3.0),
    ("treble", "r", -1.0, 3.0),
    ("treble", "blocksize", 0.0, 32768.0),
    ("treble", "b", 0.0, 32768.0),
    ("trim", "start_frame", -1.0, f64::INFINITY),
    ("trim", "end_frame", 0.0, f64::INFINITY),
    ("volume", "precision", 0.0, 2.0),
    ("volume", "eval", 0.0, 1.0),
    ("volume", "replaygain", 0.0, 3.0),
    ("volume", "replaygain_preamp", -15.0, 15.0),
    ("vstack", "inputs", 2.0, f64::INFINITY),
    ("xfade", "transition", -1.0, 57.0),
    ("xstack", "inputs", 2.0, f64::INFINITY),
];

/// An error when an option of a filter is a number outside its range.
pub fn in_range(filter: &str, option: &str, value: &str) -> anyhow::Result<()> {
    // `inf` and `nan` are names here (fps round=inf), not numbers.
    let Some(v) = value.trim().parse::<f64>().ok().filter(|v| v.is_finite()) else { return Ok(()) };
    match RANGES.iter().find(|r| r.0 == filter && r.1 == option) {
        Some((_, _, lo, hi)) if !(*lo..=*hi).contains(&v) => {
            anyhow::bail!("{filter}: Value {value} for parameter '{option}' out of range [{lo} - {hi}]")
        }
        _ => Ok(()),
    }
}

/// Why an option of a filter changes nothing, if it is one of [`NO_EFFECT`].
pub fn no_effect(filter: &str, option: &str) -> Option<&'static str> {
    NO_EFFECT.iter().find(|x| x.0 == filter && x.1 == option).map(|x| x.2)
}

/// `retina -h filter=NAME`: its pads and its options.
pub fn help(name: &str) -> Option<String> {
    let d = find(name)?;
    let mut s = format!("Filter {}\n  {}\n  pads {}\n", d.name, d.help, d.pads);
    if !d.shorthand.is_empty() {
        s += &format!("  positional values: {}\n", d.shorthand.join(":"));
    }
    s += "  options:\n";
    for o in d.options {
        match no_effect(d.name, o) {
            Some(why) => s += &format!("    {o} (changes nothing here: {why})\n"),
            None => s += &format!("    {o}\n"),
        }
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::super::filter::Env;
    use super::super::graph::Opts;
    use super::*;

    /// Values tried for an option until the filter takes one: what its type can be.
    const VALUES: [&str; 22] = [
        "1",
        "0",
        "2",
        "0.5",
        "PTS",
        "10",
        "red",
        "64x48",
        "stereo",
        "48000",
        "s16",
        "yuv420p",
        "bicubic",
        "add",
        "0_0|w0_0",
        "none",
        "16/9",
        "3x2",
        "full",
        "auto",
        "100",
        "mono|c0=c0",
    ];

    /// What some filters need beside the option that is looked at.
    fn needs(filter: &str, option: &str) -> Vec<&'static str> {
        let all: &[&str] = match filter {
            "drawtext" => &["text=x", "textfile=x"],
            "pan" => &["args=mono|c0=c0"],
            "xstack" => &["layout=0_0|w0_0", "grid=2x2"],
            "metadata" | "ametadata" => &["mode=print"],
            "adelay" => &["delays=1"],
            _ => &[],
        };
        all.iter().filter(|o| o.split('=').next() != Some(option)).take(1).copied().collect()
    }

    /// An option that a filter lists is read by it, or is in
    /// NO_EFFECT with the reason. One that is neither would be refused when it is given
    /// (`run::configure`), and here it fails the test.
    #[test]
    fn every_listed_option_is_read_or_has_a_reason() {
        // A subtitle file that exists, for the filters that open one.
        let srt = std::env::temp_dir().join(format!("retina-options-{}.srt", std::process::id()));
        std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:01,000\nx\n").unwrap();
        let name = srt.to_str().unwrap().replace('\\', "/").replace(':', "\\:");
        let mut bad = vec![];
        for d in families().into_iter().flatten() {
            for o in d.options {
                if no_effect(d.name, o).is_some() {
                    continue;
                }
                let read = VALUES.iter().any(|v| {
                    let mut args = vec![format!("{o}={v}")];
                    if matches!(d.name, "subtitles" | "ass") && !matches!(*o, "filename" | "f") {
                        args.insert(0, format!("filename={name}"));
                    }
                    args.extend(needs(d.name, o).into_iter().map(String::from));
                    let Ok(opts) = Opts::parse(Some(&args.join(":")), d.shorthand) else { return false };
                    // Read when it is made, whether or not the value pleases it.
                    let _ = (d.make)(&opts, &Env { index: 0, linked_inputs: 2, _p: std::marker::PhantomData });
                    !opts.unread().contains(o)
                });
                if !read {
                    bad.push(format!("{} {o}", d.name));
                }
            }
        }
        std::fs::remove_file(&srt).unwrap();
        super::super::filters::take_notes();
        assert!(bad.is_empty(), "options that nothing reads and NO_EFFECT does not explain: {}", bad.join(", "));
    }

    #[test]
    fn no_effect_and_ranges_name_listed_options() {
        for (f, o, why) in NO_EFFECT {
            assert!(why.len() > 10, "{f} {o}");
            assert!(find(f).is_some_and(|d| d.options.contains(o)), "{f} has no option {o}");
        }
        for (f, o, lo, hi) in RANGES {
            assert!(lo < hi && find(f).is_some_and(|d| d.options.contains(o)), "{f} {o}");
        }
        assert!(in_range("highpass", "f", "1e6").is_err() && in_range("highpass", "f", "200").is_ok() && in_range("highpass", "f", "t*2").is_ok());
    }
}
