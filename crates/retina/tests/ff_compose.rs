//! Family D end to end, through the `retina` binary only (no FFmpeg): overlay, stacks,
//! concat, xfade, fade, subtitles, loop and the MP4 frame sync, on pictures made by Retina's
//! own `color` source.

mod common;
use common::{s, tmp, BIN};
use std::path::Path;
use std::process::Command;

fn retina(dir: &Path, args: &[&str]) -> Vec<u8> {
    let o = Command::new(BIN).current_dir(dir).args(args).output().unwrap();
    assert!(o.status.success(), "retina {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr));
    o.stdout
}

/// Gray frames of a filtergraph (`-f rawvideo -pix_fmt gray -`).
fn gray(dir: &Path, graph: &str, w: usize, h: usize) -> Vec<Vec<u8>> {
    let out = retina(dir, &["-v", "error", "-filter_complex", graph, "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
    assert_eq!(out.len() % (w * h), 0, "{graph}: {} bytes is not a whole number of {w}x{h} frames", out.len());
    out.chunks(w * h).map(|c| c.to_vec()).collect()
}

fn frames_of(dir: &Path, file: &str) -> (u64, String) {
    let o = retina(
        dir,
        &["probe", "-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=nb_read_frames,width,height", "-of", "csv=p=0", file],
    );
    let t = String::from_utf8(o).unwrap();
    let f: Vec<&str> = t.trim().split(',').collect();
    (f[2].parse().unwrap(), format!("{}x{}", f[0], f[1]))
}

#[test]
fn overlay_draws_the_second_input_at_x_y() {
    let d = tmp("ff_compose", "overlay");
    let f = gray(&d, "color=c=red:s=64x48:d=1:r=10[bg];color=c=white:s=16x16:d=1:r=10[fg];[bg][fg]overlay=8:4", 64, 48);
    assert_eq!(f.len(), 10);
    for p in &f {
        assert!(p[5 * 64 + 9] > 240, "inside the overlay: {}", p[5 * 64 + 9]);
        assert!((60..90).contains(&p[0]), "red background: {}", p[0]);
        assert!((60..90).contains(&p[20 * 64 + 30]));
    }
}

#[test]
fn stacks_lay_inputs_out() {
    let d = tmp("ff_compose", "stacks");
    let h = gray(&d, "color=c=black:s=32x16:d=0.5:r=10[a];color=c=white:s=16x16:d=0.5:r=10[b];[a][b]hstack", 48, 16);
    assert_eq!(h.len(), 5);
    assert!(h[0][31] < 10 && h[0][32] > 240);
    let v = gray(&d, "color=c=black:s=16x16:d=0.5:r=10[a];color=c=white:s=16x8:d=0.5:r=10[b];[a][b]vstack", 16, 24);
    assert!(v[0][15 * 16] < 10 && v[0][16 * 16] > 240);
    let x = gray(&d, "color=c=white:s=16x16:d=0.2:r=10,split=4[a][b][c][e];[a][b][c][e]xstack=inputs=4:layout=0_0|w0_0|0_h0|w0_h0", 32, 32);
    assert!(x[0].iter().all(|&p| p > 240));
}

#[test]
fn concat_and_xfade_count_frames_as_ffmpeg() {
    let d = tmp("ff_compose", "concat");
    let c = gray(&d, "color=c=black:s=16x16:d=0.5:r=10[a];color=c=white:s=16x16:d=1:r=10[b];[a][b]concat=n=2:v=1:a=0", 16, 16);
    assert_eq!(c.len(), 15);
    assert!(c[4][0] < 10 && c[5][0] > 240);
    let x = gray(&d, "color=c=black:s=16x16:d=1:r=10[a];color=c=white:s=16x16:d=1:r=10[b];[a][b]xfade=transition=fade:duration=0.2:offset=0.5", 16, 16);
    // The first input until the offset (5 frames), then all of the second (the first ones blended).
    assert_eq!(x.len(), 15);
    assert!(x[4][0] < 10 && x[6][0] > 100 && x[14][0] > 240);
}

#[test]
fn fade_in_starts_from_black() {
    let d = tmp("ff_compose", "fade");
    let f = gray(&d, "color=c=white:s=16x16:d=1:r=10,fade=in:0:5", 16, 16);
    assert_eq!(f.len(), 10);
    assert!(f[0][0] < 3);
    assert!(f[1][0] > f[0][0] && f[2][0] > f[1][0]);
    assert!(f[9][0] > 250);
}

#[test]
fn subtitles_burn_text_while_a_cue_is_on() {
    let d = tmp("ff_compose", "subs");
    std::fs::write(d.join("s.srt"), "1\n00:00:00,200 --> 00:00:00,600\nHello\n").unwrap();
    let f = gray(&d, "color=c=black:s=320x240:d=1:r=10,subtitles=s.srt", 320, 240);
    let bright = |p: &Vec<u8>| p.iter().filter(|&&v| v > 200).count();
    assert_eq!(bright(&f[0]), 0);
    // 13 px text at 240p: FFmpeg lights 32 pixels over 200, Retina about as many.
    assert!(bright(&f[3]) > 20, "text on frame 3");
    assert_eq!(bright(&f[8]), 0);
}

#[test]
fn still_loop_and_mp4_frame_sync() {
    let d = tmp("ff_compose", "sync");
    retina(&d, &["-v", "error", "-f", "lavfi", "-i", "color=c=blue:s=64x48:d=0.1", "-frames:v", "1", "still.png"]);
    retina(&d, &["-v", "error", "-loop", "1", "-i", "still.png", "-t", "2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "slide.mp4"]);
    assert_eq!(frames_of(&d, "slide.mp4"), (50, "64x48".into()));
    // 25 fps sped up 2x: FFmpeg's default (VFR) MP4 sync drops frames that share a 1/25 s
    // tick; FFmpeg 8 writes 26 frames here.
    retina(&d, &["-v", "error", "-f", "lavfi", "-i", "color=c=red:s=64x48:d=2:r=25", "-vf", "setpts=0.5*PTS", "-c:v", "libx264", "fast.mp4"]);
    assert_eq!(frames_of(&d, "fast.mp4").0, 26);
    // -r 10 on 2 s at 25 fps: constant rate; FFmpeg 8 writes 22 frames.
    retina(&d, &["-v", "error", "-f", "lavfi", "-i", "color=c=red:s=64x48:d=2:r=25", "-r", "10", "-c:v", "libx264", "r10.mp4"]);
    assert_eq!(frames_of(&d, "r10.mp4").0, 22);
    let _ = s(&d);
}
