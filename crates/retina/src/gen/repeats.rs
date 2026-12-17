//! Synthetic controls for repeat evidence (M05): small 4:2:0 pictures written losslessly as VP9
//! in WebM, so that every decoded sample is the one generated. Nothing is recorded.
//!
//! The movement clip moves a 16-pixel luma bar four pixels per frame; a luma tag in the first
//! sample makes every authored picture unique. The hold repeats one picture. The mixed clip
//! inserts two adjacent copies (15 and 16 repeat 14), a chroma-only change (21), a one-sample
//! luma change (25), a one-sample chroma change (30) and a picture that returns (35 is 4).

use crate::media::frame::Yuv;
use crate::media::mkvmux::{self, Block, VCodec, VTrack};
use crate::media::vpxenc::{VpxEnc, VpxOpts};
use anyhow::{Context, Result};
use std::path::Path;

pub const W: usize = 96;
pub const H: usize = 64;
pub const N: usize = 49;

fn picture(w: usize, h: usize, y: Vec<u8>) -> Yuv {
    let c = w.div_ceil(2) * h.div_ceil(2);
    Yuv { w, h, y, u: vec![128; c], v: vec![128; c] }
}

/// Frame `i` of a bar moving 4 pixels a frame, tagged with `16 + i` in its first sample.
pub fn bar(i: usize, w: usize, h: usize) -> Yuv {
    let row: Vec<u8> = (0..w).map(|x| if (x + w - (4 * i) % w) % w < 16 { 180 } else { 80 }).collect();
    let mut y = row.repeat(h);
    y[0] = (16 + i % 200) as u8;
    picture(w, h, y)
}

pub fn movement() -> Vec<Yuv> {
    (0..N).map(|i| bar(i, W, H)).collect()
}

pub fn hold() -> Vec<Yuv> {
    vec![bar(0, W, H); N]
}

pub fn mixed() -> Vec<Yuv> {
    let mut m = movement();
    m[15] = m[14].clone();
    m[16] = m[14].clone();
    m[21] = Yuv { u: vec![136; m[20].u.len()], ..m[20].clone() };
    let mut f = m[24].clone();
    f.y[0] += 1;
    m[25] = f;
    let mut f = m[29].clone();
    f.u[0] += 1;
    m[30] = f;
    m[35] = m[4].clone();
    m
}

/// Writes `frames` as lossless VP9 in WebM at `fps` (millisecond ticks), with an alpha plane
/// per frame when given, and DefaultDuration when `default_ns` is given.
pub fn write_webm(path: &Path, frames: &[Yuv], fps: u32, alpha: Option<&[Vec<u8>]>, default_ns: Option<u64>) -> Result<()> {
    let ms: Vec<i64> = (0..frames.len()).map(|i| (i as f64 * 1000.0 / fps as f64).round() as i64).collect();
    write_webm_at(path, frames, &ms, fps, alpha, default_ns)
}

/// [`write_webm`] with each frame's block time given, in milliseconds.
pub fn write_webm_at(path: &Path, frames: &[Yuv], ms: &[i64], fps: u32, alpha: Option<&[Vec<u8>]>, default_ns: Option<u64>) -> Result<()> {
    let (w, h) = (frames[0].w, frames[0].h);
    let opts = VpxOpts {
        lossless: Some(true),
        deadline: "realtime".into(),
        cpu_used: Some(8),
        threads: 1,
        keyint: Some(frames.len() as u32),
        lag: Some(0),
        ..Default::default()
    };
    let encode = |pics: &mut dyn Iterator<Item = Yuv>| -> Result<Vec<crate::media::vpxenc::Packet>> {
        let mut enc = VpxEnc::new(w, h, (1, fps as i32), &opts)?;
        for (i, p) in pics.enumerate() {
            enc.push(&p, i as i64, 1)?;
        }
        enc.finish()
    };
    let packets = encode(&mut frames.iter().cloned())?;
    anyhow::ensure!(packets.len() == frames.len(), "the encoder gave {} packets for {} frames", packets.len(), frames.len());
    let alpha_packets = match alpha {
        Some(a) => {
            let p = encode(&mut a.iter().map(|plane| picture(w, h, plane.clone())))?;
            anyhow::ensure!(p.len() == frames.len(), "alpha packets");
            Some(p)
        }
        None => None,
    };
    let blocks: Vec<Block> = packets
        .into_iter()
        .enumerate()
        .map(|(i, p)| Block { track: 1, ms: ms[i], key: p.key, data: p.data, discard_ns: 0, additional: alpha_packets.as_ref().map(|a| a[i].data.clone()) })
        .collect();
    let v = VTrack {
        codec: VCodec::Vp9,
        width: w as u32,
        height: h as u32,
        display: None,
        color: None,
        default_ns,
        alpha: alpha.is_some(),
        prim_trc: (None, None),
        tags: Default::default(),
    };
    mkvmux::write(path, true, Some(&v), None, blocks, &[]).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

/// The scenario name of `retina gen`.
pub const SCENARIO: &str = "repeats-m05";

/// Writes `movement.webm`, `hold.webm` and `mixed.webm` to `dir`, and the expected answers to
/// `dir/labels/labels.json`, which no command reads.
pub fn write_set(dir: &Path) -> Result<serde_json::Value> {
    std::fs::create_dir_all(dir.join("labels"))?;
    for (name, frames) in [("movement", movement()), ("hold", hold()), ("mixed", mixed())] {
        write_webm(&dir.join(format!("{name}.webm")), &frames, 30, None, None)?;
    }
    let labels = serde_json::json!({
        "set": SCENARIO,
        "frames": N,
        "size": [W, H],
        "note": "frame ranges are [first, end) of later frame ids; the clips are lossless, so decoded samples equal the generated ones",
        "cases": [
            {"clip": "movement.webm", "exact_adjacent": [], "exact_recurrences": [], "near_identical": [], "inferred_stutter": []},
            {"clip": "hold.webm", "exact_adjacent": [[1, 49]], "exact_recurrences": [], "near_identical": [], "inferred_stutter": []},
            {"clip": "mixed.webm", "exact_adjacent": [[15, 17]], "exact_recurrences": [{"frame": 35, "matches_frame": 4}],
             "near_identical": [[25, 26], [30, 31]], "inferred_stutter": [[15, 17], [25, 26], [30, 31]],
             "unequal_above_near": [21]},
        ],
    });
    std::fs::write(dir.join("labels/labels.json"), serde_json::to_vec_pretty(&labels)?)?;
    Ok(labels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mixed_clip_is_what_the_report_describes() {
        let m = mixed();
        assert_eq!(m.len(), N);
        let same = |a: &Yuv, b: &Yuv| a.y == b.y && a.u == b.u && a.v == b.v;
        let adjacent: Vec<usize> = (1..N).filter(|&i| same(&m[i - 1], &m[i])).collect();
        assert_eq!(adjacent, [15, 16]);
        assert!(same(&m[35], &m[4]) && !same(&m[35], &m[34]));
        assert_eq!(m[21].y, m[20].y);
        let movement = movement();
        assert!((1..N).all(|i| !same(&movement[i - 1], &movement[i])));
    }
}
