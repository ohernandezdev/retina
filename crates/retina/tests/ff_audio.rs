//! The FFmpeg-compatible audio filters and outputs end to end: the `retina` binary on sounds
//! made here (no FFmpeg). `scripts/compat.sh` compares against FFmpeg with per-case tolerances; these
//! tests pin the behaviour that must hold without it (lengths, levels, pitch, formats).

mod common;

use common::*;
use retina::media::audio::{self, Pcm};
use std::path::Path;

fn stereo(seconds: f64, f: impl Fn(f64, usize) -> f32, rate: u32) -> Pcm {
    let n = (seconds * rate as f64).round() as usize;
    let samples = (0..n).flat_map(|i| [f(i as f64 / rate as f64, 0), f(i as f64 / rate as f64, 1)]).collect();
    Pcm { channel_mask: 0, rate, channels: 2, samples, codec: "pcm".into() }
}

fn write(p: &Pcm, path: &Path) {
    audio::write_wav(p, path).unwrap();
}

fn read(path: &Path) -> Pcm {
    audio::decode_file(path).unwrap().expect("an audio stream")
}

fn ok(args: &[&str]) -> String {
    let out = run(args);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "retina {args:?} failed: {err}");
    err
}

fn rms_db(x: &[f32]) -> f64 {
    let e: f64 = x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len().max(1) as f64;
    10.0 * e.log10()
}

/// Rising zero crossings per second of channel 0.
fn pitch(p: &Pcm) -> f64 {
    let c = p.channels;
    let x: Vec<f32> = p.samples.iter().step_by(c).copied().collect();
    let n = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    n as f64 / (x.len() as f64 / p.rate as f64)
}

#[test]
fn speech_wav_16k_mono_keeps_length_and_level() {
    let d = tmp("ff_audio", "stt");
    let src = d.join("in.wav");
    write(&stereo(3.0, |t, _| sine(t, 440.0, 0.5), 48_000), &src);
    let out = d.join("o.wav");
    ok(&["-v", "error", "-y", "-i", s(&src), "-ar", "16000", "-ac", "1", s(&out)]);
    let p = read(&out);
    assert_eq!((p.rate, p.channels), (16_000, 1));
    // swr's count: ceil(N / 3) for 48 to 16 kHz.
    assert_eq!(p.frames(), 48_000);
    // s16 output: the stereo pair is averaged (no loss of level).
    let lvl = rms_db(&p.samples[1600..p.samples.len() - 1600]);
    assert!((lvl - (20.0 * (0.5f64 / 2f64.sqrt()).log10())).abs() < 0.05, "level {lvl}");
    assert!((pitch(&p) - 440.0).abs() < 2.0);
}

#[test]
fn loudnorm_measures_and_normalises() {
    let d = tmp("ff_audio", "loudnorm");
    let src = d.join("in.wav");
    // A 997 Hz tone at -20 dBFS in both channels is close to -20 LUFS; a quieter last second
    // gives it a loudness range (pass two goes linear only with one).
    write(&stereo(8.0, |t, _| sine(t, 997.0, if t < 7.0 { 0.1 } else { 0.05 }), 48_000), &src);
    let err = ok(&["-hide_banner", "-nostats", "-i", s(&src), "-af", "loudnorm=I=-16:TP=-1.5:LRA=11:print_format=json", "-f", "null", "-"]);
    let j: serde_json::Value = serde_json::from_str(&err[err.rfind('{').unwrap()..=err.rfind('}').unwrap()]).unwrap();
    let num = |k: &str| j[k].as_str().unwrap().parse::<f64>().unwrap();
    assert!((num("input_i") + 20.5).abs() < 0.5, "input_i {}", num("input_i"));
    assert!((num("input_tp") + 20.0).abs() < 0.2, "input_tp {}", num("input_tp"));
    assert_eq!(j["normalization_type"], "dynamic");
    // Pass two with the measured values: one linear gain to -16 LUFS.
    let out = d.join("norm.wav");
    let af = format!(
        "loudnorm=I=-16:TP=-1.5:LRA=11:measured_I={}:measured_TP={}:measured_LRA={}:measured_thresh={}:linear=true:print_format=json",
        j["input_i"].as_str().unwrap(),
        j["input_tp"].as_str().unwrap(),
        j["input_lra"].as_str().unwrap(),
        j["input_thresh"].as_str().unwrap()
    );
    let err = ok(&["-hide_banner", "-nostats", "-y", "-i", s(&src), "-af", &af, s(&out)]);
    assert!(err.contains("\"normalization_type\" : \"linear\""), "{err}");
    let p = read(&out);
    assert_eq!(p.rate, 48_000, "linear mode keeps the rate");
    let gain = rms_db(&p.samples) - rms_db(&read(&src).samples);
    assert!((gain - (-16.0 - num("input_i"))).abs() < 0.3, "gain {gain} dB");
}

#[test]
fn ebur128_and_astats_report_the_tone() {
    let d = tmp("ff_audio", "meters");
    let src = d.join("in.wav");
    write(&stereo(5.0, |t, _| sine(t, 997.0, 0.1), 48_000), &src);
    let err = ok(&["-hide_banner", "-nostats", "-i", s(&src), "-af", "ebur128=peak=true", "-f", "null", "-"]);
    let i = err.lines().skip_while(|l| !l.contains("Integrated loudness")).nth(1).unwrap();
    let v: f64 = i.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!((v + 20.0).abs() < 0.3, "{i}");
    assert!(err.contains("True peak:"), "{err}");
    let err = ok(&["-hide_banner", "-nostats", "-i", s(&src), "-af", "astats=measure_perchannel=none", "-f", "null", "-"]);
    let rms = err.lines().find(|l| l.contains("RMS level dB:")).unwrap();
    let v: f64 = rms.rsplit(' ').next().unwrap().parse().unwrap();
    assert!((v - 20.0 * (0.1f64 / 2f64.sqrt()).log10()).abs() < 0.05, "{rms}");
    assert!(!err.contains("Channel: 1"));
}

#[test]
fn atempo_halves_the_length_and_keeps_the_pitch() {
    let d = tmp("ff_audio", "atempo");
    let src = d.join("in.wav");
    write(&stereo(4.0, |t, _| sine(t, 300.0, 0.4), 48_000), &src);
    for (tempo, want) in [("2", 2.0), ("0.5", 8.0), ("2,atempo=2", 1.0)] {
        let out = d.join(format!("t{tempo}.wav").replace(',', "_"));
        ok(&["-v", "error", "-y", "-i", s(&src), "-af", &format!("atempo={tempo}"), s(&out)]);
        let p = read(&out);
        let secs = p.frames() as f64 / p.rate as f64;
        assert!((secs - want).abs() < 0.05, "atempo={tempo}: {secs} s");
        assert!((pitch(&p) - 300.0).abs() < 6.0, "atempo={tempo}: pitch {}", pitch(&p));
    }
}

#[test]
fn amix_converts_a_voice_at_another_rate() {
    let d = tmp("ff_audio", "amix");
    let music = d.join("music.wav");
    let voice = d.join("voice.wav");
    write(&stereo(3.0, |t, _| sine(t, 220.0, 0.2), 48_000), &music);
    let mut v = sound(2.0, |t| sine(t, 1000.0, 0.3));
    v.rate = 48_000;
    let v = Pcm { rate: 44_100, samples: (0..88_200).map(|i| sine(i as f64 / 44_100.0, 1000.0, 0.3)).collect(), ..v };
    write(&v, &voice);
    let out = d.join("mix.wav");
    ok(&[
        "-v",
        "error",
        "-y",
        "-i",
        s(&music),
        "-i",
        s(&voice),
        "-filter_complex",
        "[1:a][0:a]sidechaincompress=threshold=0.05:ratio=8[m];[m][1:a]amix=inputs=2:duration=longest",
        s(&out),
    ]);
    let p = read(&out);
    // The first input's format: the voice (44.1 kHz mono) ducks and joins the music.
    assert_eq!((p.rate, p.channels), (44_100, 1));
    assert!((p.frames() as f64 / 44_100.0 - 2.0).abs() < 0.02, "{} frames", p.frames());
}

#[test]
fn encoded_outputs_decode_back() {
    let d = tmp("ff_audio", "outputs");
    let src = d.join("in.wav");
    let pcm = stereo(2.0, |t, c| sine(t, if c == 0 { 440.0 } else { 660.0 }, 0.3), 48_000);
    write(&pcm, &src);
    // ADTS: frames of 1024 samples behind 0xFFF syncwords (Retina does not read raw .aac).
    let adts = d.join("a.aac");
    ok(&["-v", "error", "-y", "-i", s(&src), s(&adts)]);
    let b = std::fs::read(&adts).unwrap();
    let (mut pos, mut frames) = (0usize, 0usize);
    while pos + 7 <= b.len() {
        assert!(b[pos] == 0xff && b[pos + 1] & 0xf0 == 0xf0, "no ADTS syncword at byte {pos}");
        pos += (((b[pos + 3] as usize & 3) << 11) | ((b[pos + 4] as usize) << 3) | (b[pos + 5] as usize >> 5)).max(7);
        frames += 1;
    }
    assert_eq!(frames, (96_000usize + 1024).div_ceil(1024));
    for (name, args) in [("a.m4a", vec!["-c:a", "aac", "-b:a", "128k"]), ("a.opus", vec![]), ("a.flac", vec![]), ("a24.wav", vec!["-c:a", "pcm_s24le"])] {
        let out = d.join(name);
        let mut a = vec!["-v", "error", "-y", "-i", s(&src)];
        a.extend(args);
        a.push(s(&out));
        ok(&a);
        let p = read(&out);
        assert_eq!(p.channels, 2, "{name}");
        let n = pcm.frames().min(p.frames());
        // Line up lossy outputs (their priming) before comparing. Both channels: a pure tone
        // repeats every period (109.09 samples at 440 Hz), so on one channel lag 109 and lag 0
        // differ by less than the codec's noise and either can win (aarch64's libopus picked
        // 109, which puts the 660 Hz channel half a period out: SNR -3 dB). 440 and 660 Hz
        // together only repeat every 218.18 samples, never on a whole sample.
        let lag = (0..3000)
            .min_by_key(|&l| {
                let e: f64 = (0..4800 * 2)
                    .map(|i| (pcm.samples[24_000 * 2 + i] - p.samples.get((24_000 + l) * 2 + i).copied().unwrap_or(0.0)) as f64)
                    .map(|x| x * x)
                    .sum();
                (e * 1e9) as i64
            })
            .unwrap();
        let sig: f64 = pcm.samples[..(n - 3000) * 2].iter().map(|&x| (x as f64).powi(2)).sum();
        let err: f64 = (0..(n - 3000) * 2).map(|i| (pcm.samples[i] - p.samples.get(i + lag * 2).copied().unwrap_or(0.0)) as f64).map(|x| x * x).sum();
        let snr = 10.0 * (sig / err.max(1e-30)).log10();
        let need = if name.ends_with("wav") || name.ends_with("flac") { 80.0 } else { 15.0 };
        assert!(snr > need, "{name}: SNR {snr:.1} dB (lag {lag})");
    }
}

#[test]
fn mp3_output_is_refused_with_alternatives() {
    let d = tmp("ff_audio", "mp3");
    let src = d.join("in.wav");
    write(&sound(0.5, |t| sine(t, 440.0, 0.3)), &src);
    let out = run(&["-v", "error", "-y", "-i", s(&src), s(&d.join("o.mp3"))]);
    assert_eq!(out.status.code(), Some(69));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("LGPL") && err.contains(".m4a"), "{err}");
}

#[test]
fn showwavespic_draws_the_waveform() {
    let d = tmp("ff_audio", "waves");
    let src = d.join("in.wav");
    write(&stereo(2.0, |t, _| sine(t, 200.0, 0.8) * if t < 1.0 { 1.0 } else { 0.1 }, 48_000), &src);
    let png = d.join("w.png");
    ok(&["-v", "error", "-y", "-i", s(&src), "-filter_complex", "showwavespic=s=400x100", "-frames:v", "1", s(&png)]);
    let dec = png::Decoder::new(std::fs::File::open(&png).unwrap());
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (400, 100));
    let col_h = |x: usize| (0..100).filter(|&y| buf[(y * 400 + x) * 4 + 3] > 0).count();
    // Loud first half, quiet second half; transparent background.
    assert!(col_h(100) > 40 && col_h(300) < 10, "{} {}", col_h(100), col_h(300));
}

#[test]
fn afade_and_volume_expressions() {
    let d = tmp("ff_audio", "fade");
    let src = d.join("in.wav");
    write(&sound(3.0, |t| sine(t, 500.0, 0.5)), &src);
    let out = d.join("f.wav");
    ok(&["-v", "error", "-y", "-i", s(&src), "-af", "afade=t=in:d=1,volume='if(lt(t,2),1,0.5)':eval=frame", s(&out)]);
    let p = read(&out);
    let seg = |a: f64, b: f64| rms_db(&p.samples[(a * 48_000.0) as usize..(b * 48_000.0) as usize]);
    let full = 20.0 * (0.5f64 / 2f64.sqrt()).log10();
    assert!(seg(0.0, 0.05) < full - 20.0);
    assert!((seg(1.2, 1.9) - full).abs() < 0.1);
    assert!((seg(2.2, 2.9) - (full - 6.02)).abs() < 0.2);
}

/// A 16-bit WAV written byte by byte: `mask` set writes a WAVE_FORMAT_EXTENSIBLE header.
fn raw_wav(path: &Path, channels: u16, mask: Option<u32>) {
    let rate = 48_000u32;
    let frames = 4800u32;
    let block = 2 * channels as u32;
    let data: Vec<u8> = (0..frames * channels as u32).flat_map(|i| (((i % 97) as i16) * 64).to_le_bytes()).collect();
    let mut fmt = vec![];
    fmt.extend_from_slice(&(if mask.is_some() { 0xFFFEu16 } else { 1 }).to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * block).to_le_bytes());
    fmt.extend_from_slice(&(block as u16).to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());
    if let Some(m) = mask {
        fmt.extend_from_slice(&22u16.to_le_bytes());
        fmt.extend_from_slice(&16u16.to_le_bytes());
        fmt.extend_from_slice(&m.to_le_bytes());
        // KSDATAFORMAT_SUBTYPE_PCM
        fmt.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
    }
    let mut f = b"RIFF".to_vec();
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(b"WAVE");
    // A chunk before `fmt ` (odd length, padded) that the reader must step over.
    f.extend_from_slice(b"junk");
    f.extend_from_slice(&3u32.to_le_bytes());
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(b"fmt ");
    f.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    f.extend_from_slice(&fmt);
    f.extend_from_slice(b"data");
    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.extend_from_slice(&data);
    let riff = (f.len() - 8) as u32;
    f[4..8].copy_from_slice(&riff.to_le_bytes());
    std::fs::write(path, f).unwrap();
}

/// ffprobe 8 names a WAV's channel layout only from a WAVE_FORMAT_EXTENSIBLE mask: a plain
/// PCM header leaves it unspecified, an optional field ("unknown" in text writers, absent from
/// JSON). Expected strings are ffprobe 8.0.1's output on the same headers.
#[test]
fn probe_gives_a_wav_channel_layout_only_from_its_channel_mask() {
    let d = tmp("ff_audio", "wav_layout");
    let probe = |p: &Path, of: &str| {
        let o = run(&["probe", "-v", "error", "-show_entries", "stream=channels,channel_layout", "-of", of, s(p)]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    let plain = d.join("plain.wav");
    raw_wav(&plain, 2, None);
    let j: serde_json::Value = serde_json::from_str(&probe(&plain, "json")).unwrap();
    assert_eq!(j["streams"][0]["channels"], 2);
    assert!(j["streams"][0].get("channel_layout").is_none(), "{j}");
    assert_eq!(probe(&plain, "csv=p=0").trim(), "2,unknown");
    assert_eq!(probe(&plain, "flat").lines().last().unwrap(), "streams.stream.0.channel_layout=\"unknown\"");
    let full = run(&["probe", "-v", "error", "-show_streams", "-show_format", "-of", "json", s(&plain)]);
    let j: serde_json::Value = serde_json::from_slice(&full.stdout).unwrap();
    assert!(j["streams"][0].get("channel_layout").is_none(), "{j}");
    // The WAV demuxer gives no start time either: absent from JSON, "N/A" in text.
    assert!(j["streams"][0].get("start_time").is_none() && j["format"].get("start_time").is_none(), "{j}");
    let o = run(&["probe", "-v", "error", "-show_entries", "stream=start_time:format=start_time", "-of", "csv=p=0", s(&plain)]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).split_whitespace().collect::<Vec<_>>(), ["N/A", "N/A"]);

    for (ch, mask, want) in [(2u16, 0x3u32, "2,stereo"), (3, 0xb, "3,2.1"), (2, 0x24, "2,2 channels (FC+BR)"), (3, 0x3, "3,unknown")] {
        let p = d.join(format!("ext{mask:x}_{ch}.wav"));
        raw_wav(&p, ch, Some(mask));
        assert_eq!(probe(&p, "csv=p=0").trim(), want, "mask {mask:#x}");
    }
}
