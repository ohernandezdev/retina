//! Measure hardware decoding speed and compare pictures with Retina's CPU decoders.
//!
//! ```text
//! cargo run --release --features hwdec --example hwbench -- full  FILE
//! cargo run --release --features hwdec --example hwbench -- sheet FILE N WIDTH seek|all [gpu|cpu] [PNG_DIR]
//! cargo run --release --features hwdec --example hwbench -- cmp   FILE N [WIDTH]
//! ```
//! The backend comes from `RETINA_HWDEC` (off, auto, nvdec, vaapi). One JSON line per run.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("hwbench measures the Linux hardware decoders (NVDEC, VA-API)");
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use retina::media::hwdec;
    use retina::media::{decode::Video, frame};
    use std::path::Path;
    use std::time::Instant;

    fn cpu_s() -> f64 {
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
        let t = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
        t(r.ru_utime) + t(r.ru_stime)
    }

    fn maxrss_mib() -> f64 {
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
        r.ru_maxrss as f64 / 1024.0
    }

    fn hw_json() -> serde_json::Value {
        #[cfg(all(feature = "hwdec", target_os = "linux"))]
        {
            let copy_ns = hwdec::nvdec::COPY_NS.load(std::sync::atomic::Ordering::Relaxed);
            let copy_b = hwdec::nvdec::COPY_BYTES.load(std::sync::atomic::Ordering::Relaxed);
            serde_json::json!({
                "used": hwdec::used(), "notes": hwdec::notes(),
                "nvdec_vram_decoder_mib": hwdec::nvdec::VRAM_PEAK.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1048576.0,
                "nvdec_copy_s": copy_ns as f64 / 1e9, "nvdec_copy_mib": copy_b as f64 / 1048576.0,
                "vaapi_copy_s": hwdec::vaapi::COPY_NS.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9,
                "vaapi_sync_s": hwdec::vaapi::SYNC_NS.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9,
            })
        }
        #[cfg(not(all(feature = "hwdec", target_os = "linux")))]
        serde_json::json!({ "used": [], "notes": ["built without the hwdec feature"] })
    }

    /// The size the GPU scales to: `RETINA_HWDEC_PRESCALE` times the final size (default 1); the
    /// CPU's area filter takes it the rest of the way.
    fn prescale(w: usize, h: usize) -> (u32, u32) {
        let k: usize = std::env::var("RETINA_HWDEC_PRESCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
        (even(w * k) as u32, even(h * k) as u32)
    }

    fn even(x: usize) -> usize {
        (x.max(2)) & !1
    }

    /// `n` display indices spread evenly over the video (the agent's contact sheet).
    fn spread(frames: usize, n: usize) -> Vec<usize> {
        if n == 0 || n >= frames {
            return (0..frames).collect();
        }
        let mut v: Vec<usize> = (0..n).map(|k| (k * 2 + 1) * frames / (2 * n)).collect();
        v.dedup();
        v
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let se: u64 = a.iter().zip(b).map(|(x, y)| (*x as i64 - *y as i64).pow(2) as u64).sum();
        if se == 0 {
            return f64::INFINITY;
        }
        let mse = se as f64 / a.len() as f64;
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }

    fn decode_set(
        path: &Path,
        want: &[usize],
        size: Option<(usize, usize)>,
        gpu_scale: bool,
        req: &hwdec::Request,
    ) -> anyhow::Result<Vec<(usize, frame::Yuv)>> {
        let mut v = Video::open(path)?;
        v.hwaccel = req.clone();
        let full = v.info.full_range;
        if gpu_scale {
            v.hw_out = size.map(|(w, h)| prescale(w, h));
        }
        let mut out = vec![];
        let bytes = size.map(|(w, h)| w * h * 3 / 2).unwrap_or(v.width as usize * v.height as usize * 3 / 2);
        v.decode(
            want,
            bytes,
            |_, p| match size {
                Some((w, h)) => frame::yuv420(p, full, w, h),
                None => frame::Yuv::from_planes(p),
            },
            |d, y| out.push((d, y)),
        )?;
        Ok(out)
    }

    pub fn main() -> anyhow::Result<()> {
        let a: Vec<String> = std::env::args().collect();
        // AV1 decodes in a `retina` worker process: the CLI built next to this example.
        let exe = std::env::current_exe()?;
        let worker = std::env::var_os("RETINA_BIN").map(std::path::PathBuf::from).unwrap_or_else(|| exe.parent().unwrap().parent().unwrap().join("retina"));
        retina::media::codec::set_av1_worker_exe(worker);
        let mode = a.get(1).map(String::as_str).unwrap_or("");
        let path = Path::new(a.get(2).ok_or_else(|| anyhow::anyhow!("usage: hwbench full|sheet|cmp FILE ..."))?);
        let t0 = Instant::now();
        let c0 = cpu_s();
        match mode {
            "full" => {
                let v = Video::open(path)?;
                let all: Vec<usize> = (0..v.frames()).collect();
                let mut sum = 0u64;
                let n = v.decode(&all, 1, |_, p| p.y[p.w / 2] as u64 + p.u[0] as u64, |_, s| sum += s)?;
                let wall = t0.elapsed().as_secs_f64();
                println!(
                    "{}",
                    serde_json::json!({"mode": "full", "file": path.file_name().unwrap().to_string_lossy(), "codec": v.codec.name(), "size": format!("{}x{}", v.width, v.height),
                    "pix_fmt": v.info.pix_fmt(), "frames": n, "expected": v.frames(), "wall_s": wall, "fps": n as f64 / wall, "cpu_s": cpu_s() - c0, "maxrss_mib": maxrss_mib(), "checksum": sum, "hw": hw_json()})
                );
            }
            "sheet" => {
                let n: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(16);
                let w: usize = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(320);
                let how = a.get(5).map(String::as_str).unwrap_or("seek");
                let gpu = a.get(6).map(String::as_str) == Some("gpu");
                let dir = a.get(7);
                let mut v = Video::open(path)?;
                let full = v.info.full_range;
                let h = even(w * v.height as usize / v.width as usize);
                let w = even(w);
                if gpu {
                    v.hw_out = Some(prescale(w, h));
                }
                let pick = spread(v.frames(), n);
                let want: Vec<usize> = if how == "all" { (0..v.frames()).collect() } else { pick.clone() };
                let chosen: std::collections::HashSet<usize> = pick.iter().copied().collect();
                let mut got: Vec<(usize, frame::Yuv)> = vec![];
                let decoded = v.decode(
                    &want,
                    w * h * 3 / 2,
                    |d, p| chosen.contains(&d).then(|| frame::yuv420(p, full, w, h)),
                    |d, y| {
                        if let Some(y) = y {
                            got.push((d, y))
                        }
                    },
                )?;
                let wall = t0.elapsed().as_secs_f64();
                if let Some(dir) = dir {
                    std::fs::create_dir_all(dir)?;
                    for (d, y) in &got {
                        frame::to_rgb(&y.planes(), false, v.info.matrix).write_png(&Path::new(dir).join(format!("f{d:06}.png")))?;
                    }
                }
                println!(
                    "{}",
                    serde_json::json!({"mode": format!("sheet-{how}"), "gpu_scale": gpu, "file": path.file_name().unwrap().to_string_lossy(), "codec": v.codec.name(), "size": format!("{}x{}", v.width, v.height),
                    "thumbs": got.len(), "thumb_size": format!("{w}x{h}"), "decoded": decoded, "wall_s": wall, "cpu_s": cpu_s() - c0, "maxrss_mib": maxrss_mib(), "hw": hw_json()})
                );
            }
            "hashes" => {
                // sha256 of every picture as packed 8-bit I420, display order: `index hash` lines.
                use sha2::Digest;
                let v = Video::open(path)?;
                let all: Vec<usize> = (0..v.frames()).collect();
                let mut lines = vec![];
                v.decode(
                    &all,
                    1,
                    |_, p| {
                        let y = frame::Yuv::from_planes(p);
                        let mut h = sha2::Sha256::new();
                        h.update(&y.y);
                        h.update(&y.u);
                        h.update(&y.v);
                        format!("{:x}", h.finalize())
                    },
                    |d, h| lines.push(format!("{d} {h}")),
                )?;
                for l in &lines {
                    println!("{l}");
                }
                eprintln!("{}", serde_json::json!({"frames": lines.len(), "expected": v.frames(), "hw": hw_json(), "wall_s": t0.elapsed().as_secs_f64()}));
            }
            "cmp" => {
                #[cfg(all(feature = "hwdec", target_os = "linux"))]
                {
                    let n: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(16);
                    let wq: usize = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let v = Video::open(path)?;
                    let want = match std::env::var("CMP_RANGE")
                        .ok()
                        .and_then(|r| r.split_once("..").map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())))
                    {
                        Some((a, b)) => (a..b).collect(),
                        None => spread(v.frames(), n),
                    };
                    let size = (wq > 0).then(|| (even(wq), even(wq * v.height as usize / v.width as usize)));
                    let hw = std::env::var("RETINA_HWDEC").unwrap_or_else(|_| "auto".into());
                    let _ = hw;
                    let off = hwdec::Request::parse(Some("none"), None)?;
                    let on = hwdec::Request::from_env();
                    let cpu = decode_set(path, &want, size, false, &off)?;
                    let gpu = decode_set(path, &want, size, false, &on)?;
                    let gpu_scaled = if size.is_some() { Some(decode_set(path, &want, size, true, &on)?) } else { None };
                    if std::env::var_os("CMP_MATRIX").is_some() {
                        for (d, g) in &gpu {
                            let row: Vec<String> = cpu.iter().map(|(_, c)| format!("{:5.1}", psnr(&c.y, &g.y).min(99.0))).collect();
                            eprintln!("hw {d:5}: {}", row.join(" "));
                        }
                    }
                    if let Ok(dir) = std::env::var("CMP_DUMP") {
                        std::fs::create_dir_all(&dir)?;
                        for (tag, set) in [("cpu", &cpu), ("hw", &gpu)] {
                            for (d, y) in set.iter() {
                                let mut b = y.y.clone();
                                b.extend_from_slice(&y.u);
                                b.extend_from_slice(&y.v);
                                std::fs::write(Path::new(&dir).join(format!("{tag}_{d}.yuv")), b)?;
                            }
                        }
                    }
                    let compare = |other: &[(usize, frame::Yuv)]| {
                        let mut exact = 0;
                        let mut worst = (f64::INFINITY, usize::MAX);
                        let mut sum = 0.0;
                        let mut finite = 0;
                        let mut missing = 0;
                        let mut size_mismatch = 0;
                        for (d, c) in &cpu {
                            let Some((_, g)) = other.iter().find(|(e, _)| e == d) else {
                                missing += 1;
                                continue;
                            };
                            if (g.w, g.h) != (c.w, c.h) {
                                size_mismatch += 1;
                                continue;
                            }
                            if g.y == c.y && g.u == c.u && g.v == c.v {
                                exact += 1;
                            }
                            let mut all = c.y.clone();
                            all.extend_from_slice(&c.u);
                            all.extend_from_slice(&c.v);
                            let mut allg = g.y.clone();
                            allg.extend_from_slice(&g.u);
                            allg.extend_from_slice(&g.v);
                            let p = psnr(&all, &allg);
                            if p < worst.0 {
                                worst = (p, *d);
                            }
                            if p.is_finite() {
                                sum += p;
                                finite += 1;
                            }
                        }
                        serde_json::json!({"compared": cpu.len() - missing - size_mismatch, "missing": missing, "size_mismatch": size_mismatch, "exact": exact,
                            "min_psnr_db": if worst.0.is_finite() { serde_json::json!(worst.0) } else { serde_json::json!("inf") }, "worst_frame": worst.1,
                            "mean_psnr_db_of_inexact": if finite > 0 { serde_json::json!(sum / finite as f64) } else { serde_json::json!(null) }})
                    };
                    println!(
                        "{}",
                        serde_json::json!({"mode": "cmp", "file": path.file_name().unwrap().to_string_lossy(), "codec": v.codec.name(), "size": format!("{}x{}", v.width, v.height), "rotation": v.rotation,
                        "pix_fmt": v.info.pix_fmt(), "frames": want.len(), "out_size": size.map(|(w, h)| format!("{w}x{h}")), "cpu_frames": cpu.len(), "hw_frames": gpu.len(),
                        "hw_vs_cpu": compare(&gpu), "gpu_scaled_vs_cpu_area": gpu_scaled.as_ref().map(|g| compare(g)), "hw": hw_json()})
                    );
                }
            }
            _ => anyhow::bail!("usage: hwbench full|sheet|cmp FILE ..."),
        }
        Ok(())
    }
}
