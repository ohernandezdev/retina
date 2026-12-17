//! Compare the decoded frame times with the durations reported by `info` and `qa`.
//! Feed one clip path per line to `RETINA_DIFFERENTIAL=1 cargo test --test differential
//! -- --ignored --nocapture`. Use test clips with eight ID bits in row 16 and a spare
//! directory: the reader writes the decoded sound next to each clip as `.pcm`.
use retina::{
    media::{audio, decode::Video},
    product,
    profile::Profile,
    qa,
};
use serde_json::{json, Value};
use std::{io::BufRead, path::Path};

fn read(path: &Path) -> anyhow::Result<Value> {
    let v = Video::open(path)?;
    let mut ids = vec![];
    v.decode(
        &(0..v.frames()).collect::<Vec<_>>(),
        1,
        |_, p| (0..8).fold(0u8, |id, k| id | (((p.y[16 * p.sy + 4 + 8 * k] > 128) as u8) << k)),
        |_, id| ids.push(id),
    )?;
    let info = product::info(path, Profile::Pixel, None, false)?;
    let qa = qa::qa(&qa::QaOpts { video: path.into(), no_audio: false, require_audio: false, repeat: None })?;
    let mut rate = 0;
    let mut channels = 0;
    if let Some(p) = audio::decode_file(path)? {
        rate = p.rate;
        channels = p.channels;
        let bytes: Vec<_> = p.samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(path.with_extension("pcm"), bytes)?;
    }
    Ok(json!([v.pts, ids, info["duration_s"], qa["video"]["duration_s"], rate, channels, qa["audio"]["duration_s"]]))
}

#[test]
#[ignore = "local FFmpeg differential harness"]
fn differential() {
    if std::env::var_os("RETINA_DIFFERENTIAL").is_none() {
        return;
    }
    for path in std::io::stdin().lock().lines().map_while(Result::ok) {
        let result = read(Path::new(&path)).unwrap_or_else(|e| json!({"error":format!("{e:#}")}));
        println!("RESULT {result}");
    }
}
