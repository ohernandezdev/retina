//! MD5s of FFmpeg 8.0.1's
//! `scale` output (`-f rawvideo -pix_fmt yuv420p`) on synthetic frames.

use super::*;
use md5::Digest;

/// (input w, h, output w, h, FFmpeg flags, MD5 of the yuv420p output).
const VECTORS: &[(usize, usize, usize, usize, &str, &str)] = &[
    (3840, 2160, 160, 90, "bicubic", "54469744f1a503918826b412568facec"),
    (3840, 2160, 160, 90, "bilinear", "1955038d9d4862851c1169fc8b1ac0f2"),
    (3840, 2160, 160, 90, "lanczos", "f6f72de8cf83d66552464ff049770469"),
    (3840, 2160, 160, 90, "area", "4307518c7531cfed8fdd96ee2060d6c5"),
    (3840, 2160, 160, 90, "neighbor", "985596da1004c0814f12cea4537440de"),
    (3840, 2160, 320, 180, "bicubic", "0ba34196446905d6999cb816f1a95e4a"),
    (3840, 2160, 320, 180, "bilinear", "8f1e72e4f99a3f5d49c64f64e7387258"),
    (3840, 2160, 320, 180, "lanczos", "2d6d782866e49101abd24cf5b35e47a4"),
    (3840, 2160, 320, 180, "area", "854cd999eadc8c65183594ac582a8618"),
    (3840, 2160, 320, 180, "neighbor", "248b32218e330941b95412617c1ae66f"),
    (3840, 2160, 161, 91, "bicubic", "728466b8d13de0b26bfd74503e3e5a19"),
    (3840, 2160, 161, 91, "bilinear", "a407475746ca3038b48666661ffc6a14"),
    (3840, 2160, 161, 91, "lanczos", "56ce3ff596532629e3cc718da60347eb"),
    (3840, 2160, 161, 91, "area", "06124acd70093dcd5e63fe08e75ed999"),
    (3840, 2160, 161, 91, "neighbor", "b16c3ebc5a5f797face49e362cc5ed7b"),
    (3840, 2160, 1920, 1080, "bicubic", "60eb5157c0ff44f09f9d7f53b45fcdf1"),
    (3840, 2160, 1920, 1080, "bilinear", "5078d69b51b5fe2404edc87ffbeb7dca"),
    (3840, 2160, 1920, 1080, "lanczos", "4ebff02bed9398b4560b1836681c5614"),
    (3840, 2160, 1920, 1080, "area", "0513d5e1b017e9f27eb2f2a3ed6eaee5"),
    (3840, 2160, 1920, 1080, "neighbor", "19de0f98da151a0a00401ea8ed88f652"),
    (3840, 2160, 2560, 1440, "bicubic", "8db389eb98b1a5dc0506b055f94ee6ba"),
    (3840, 2160, 2560, 1440, "bilinear", "8b4ffb0f7775e17f22223f0a6623b343"),
    (3840, 2160, 2560, 1440, "lanczos", "c2153e2a6268d04c791597a42e13a1ad"),
    (3840, 2160, 2560, 1440, "area", "4bffecec217e398985fae5e246fcbd4f"),
    (3840, 2160, 2560, 1440, "neighbor", "dedfa3409f61358756881ffd44a1d56f"),
    (3840, 2160, 100, 100, "bicubic", "eef0c26a3fa3bd4d2ad897cd32268998"),
    (3840, 2160, 100, 100, "bilinear", "144b383835415133113b0c55a7c46f7d"),
    (3840, 2160, 100, 100, "lanczos", "e257484c0262137089cfb4d3b302ab11"),
    (3840, 2160, 100, 100, "area", "e83b8ce59056af8d933cc3fbda4cdb01"),
    (3840, 2160, 100, 100, "neighbor", "a826cf98ec833815db6f057d48654b40"),
    (1280, 720, 160, 90, "bicubic", "0a8cea30c61b6ef5ce0561f7c6872400"),
    (1280, 720, 160, 90, "bilinear", "d0a1d3559a43a1f551332452f7b624f7"),
    (1280, 720, 160, 90, "lanczos", "cffee05209b8f228d0ff4b43a25e52fb"),
    (1280, 720, 160, 90, "area", "66323107dfec70bf1caf4c6b7be418ca"),
    (1280, 720, 160, 90, "neighbor", "b66893f785d2f02eba7969dca528b7c4"),
    (1280, 720, 320, 180, "bicubic", "7dba3545154f15fadc80768796a110d2"),
    (1280, 720, 320, 180, "bilinear", "80343b97ea65ea1bf07e11810b8197ee"),
    (1280, 720, 320, 180, "lanczos", "867a246a8fc2c8b9d278009213e4955c"),
    (1280, 720, 320, 180, "area", "e1f3dadceec3259bb9267bab868a45e3"),
    (1280, 720, 320, 180, "neighbor", "709dc3171ebd876167e335660417f57c"),
    (1280, 720, 161, 91, "bicubic", "31833737e2580009ba9e44d4fbdab366"),
    (1280, 720, 161, 91, "bilinear", "cebcab5712bfc7dffd2748eef521ae09"),
    (1280, 720, 161, 91, "lanczos", "1c285a94f29a50831aa9d7cbbf29a2cd"),
    (1280, 720, 161, 91, "area", "22a3718c8ff90c8288b38e18305984af"),
    (1280, 720, 161, 91, "neighbor", "b3237a74d06774ff7f1e2a942adaa5b2"),
    (1280, 720, 1920, 1080, "bicubic", "7f100407a04bcf0e887870881ebf0650"),
    (1280, 720, 1920, 1080, "bilinear", "ef749ff7f8216a259eab0a05a61951bb"),
    (1280, 720, 1920, 1080, "lanczos", "0f8e823d7d7bc191c29749e038fa9380"),
    (1280, 720, 1920, 1080, "area", "67c3be51e200ebdce33f54f7521bf6c1"),
    (1280, 720, 1920, 1080, "neighbor", "2a89d72dabddf89d6243c3c40faf4311"),
    (1280, 720, 2560, 1440, "bicubic", "74dfc1ff3816655103fd30d8a9f023c0"),
    (1280, 720, 2560, 1440, "bilinear", "1ef2782db757e13b37d653ef607b7245"),
    (1280, 720, 2560, 1440, "lanczos", "035bac9a42fd9764b4d42c23d0c684f2"),
    (1280, 720, 2560, 1440, "area", "1ef2782db757e13b37d653ef607b7245"),
    (1280, 720, 2560, 1440, "neighbor", "8166f989eaa21cdd7b36bef3807f254b"),
    (1280, 720, 100, 100, "bicubic", "1d5d524a6b3cc19f967671aa1705439f"),
    (1280, 720, 100, 100, "bilinear", "26ccd541e1eda8c4a868b09e9d345a4b"),
    (1280, 720, 100, 100, "lanczos", "98ac63c19e1d808ef67e7d8ea66155fb"),
    (1280, 720, 100, 100, "area", "f97b1be589060593e3c35b0010adf644"),
    (1280, 720, 100, 100, "neighbor", "59229b63d379864cc77d5e84f1c02bda"),
    (641, 361, 160, 90, "bicubic", "cff2c8fdb175741725898980ddc99ba4"),
    (641, 361, 160, 90, "bilinear", "5eb4949080be84651e9e558a5b8b3065"),
    (641, 361, 160, 90, "lanczos", "0ba5b24eb31cdd16a1b76a528900095d"),
    (641, 361, 160, 90, "area", "4c53d465ac9903f2a662c1805cfb423b"),
    (641, 361, 160, 90, "neighbor", "be0b85046ae85ed213304b25acbe32e9"),
    (641, 361, 320, 180, "bicubic", "17680655d17919fc02222694ef7592cc"),
    (641, 361, 320, 180, "bilinear", "96e4d16caf28e9e7e516d321896c6619"),
    (641, 361, 320, 180, "lanczos", "782ecb276085d3ecc7f1c19197d72bb2"),
    (641, 361, 320, 180, "area", "7574360c723f5a03a3bbe4f16cee7864"),
    (641, 361, 320, 180, "neighbor", "d766bac263c5321d5d4b86043f24c94d"),
    (641, 361, 161, 91, "bicubic", "0a63a6883d45f858d33dbf7b4e9b679c"),
    (641, 361, 161, 91, "bilinear", "23cb92f724d9249ab06f893ddc0d5099"),
    (641, 361, 161, 91, "lanczos", "652075064cac72529f1b896155a259f5"),
    (641, 361, 161, 91, "area", "3319cc92cdf885aee73d54258f1c633a"),
    (641, 361, 161, 91, "neighbor", "c69546e1add8d6ee5dc2c2741dccc5c2"),
    (641, 361, 1920, 1080, "bicubic", "836b70718ce58c79f7b36f24484a3c26"),
    (641, 361, 1920, 1080, "bilinear", "8c55f4fe12e72ce59b5cd95507f96be0"),
    (641, 361, 1920, 1080, "lanczos", "55e4d7c3833cd17067fc1618b955f795"),
    (641, 361, 1920, 1080, "area", "0957e778312317b18a0aa81d38357cc0"),
    (641, 361, 1920, 1080, "neighbor", "6db6bc327ed5602c1efd223ffd5a303c"),
    (641, 361, 2560, 1440, "bicubic", "e9603c7fd825fd0402b9035dca5768a7"),
    (641, 361, 2560, 1440, "bilinear", "7491067f8a3f652022b9661fc538fa94"),
    (641, 361, 2560, 1440, "lanczos", "057168a09ee3166df082c61c6f9da3a0"),
    (641, 361, 2560, 1440, "area", "6b3b9ba581cfe11c5f65f3d4a7c6223f"),
    (641, 361, 2560, 1440, "neighbor", "a0fbafb7df9f34d59466ee1f342b17ff"),
    (641, 361, 100, 100, "bicubic", "4262b5c7d6e30f5780a37cf7003dcda5"),
    (641, 361, 100, 100, "bilinear", "cbac9be0c8438d3fe94b6ed9bb054d21"),
    (641, 361, 100, 100, "lanczos", "580ac9c7fc47e34ff1f84f756863b4fc"),
    (641, 361, 100, 100, "area", "dbf837b686594d97d4c2d51ca507c449"),
    (641, 361, 100, 100, "neighbor", "1e59e7c67f78b6489b270cc759349065"),
];

fn algo(flags: &str) -> Algo {
    match flags {
        "bicubic" => Algo::Bicubic,
        "bilinear" => Algo::Bilinear,
        "lanczos" => Algo::Lanczos,
        "area" => Algo::Area,
        "neighbor" => Algo::Point,
        _ => unreachable!("{flags}"),
    }
}

/// Reproduce the input used to measure the reference hashes.
fn synthetic(w: usize, h: usize) -> Yuv {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut y = Vec::with_capacity(w * h);
    for j in 0..h {
        for i in 0..w {
            y.push(((3 * i + 5 * j + 11 * ((i * j) % 7)) % 256) as u8);
        }
    }
    let (mut u, mut v) = (Vec::with_capacity(cw * ch), Vec::with_capacity(cw * ch));
    for j in 0..ch {
        for i in 0..cw {
            u.push(((2 * i + j) % 256) as u8);
            v.push((255 - i as i64 - 2 * j as i64).rem_euclid(256) as u8);
        }
    }
    Yuv { w, h, y, u, v }
}

fn md5_of(y: &Yuv) -> String {
    let mut h = md5::Md5::default();
    h.update(&y.y);
    h.update(&y.u);
    h.update(&y.v);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn run(src: &Yuv, dw: usize, dh: usize, a: Algo) -> Yuv {
    let p = plan(src.w, src.h, dw, dh, a, false).expect("in scope");
    scale_planes(&src.planes(), &p)
}

#[test]
fn ffmpeg_vectors() {
    let mut frames: HashMap<(usize, usize), Yuv> = HashMap::new();
    let mut bad = Vec::new();
    for &(sw, sh, dw, dh, flags, want) in VECTORS {
        let src = frames.entry((sw, sh)).or_insert_with(|| synthetic(sw, sh));
        let got = md5_of(&run(src, dw, dh, algo(flags)));
        let ok = got == want;
        eprintln!("{} {sw}x{sh} -> {dw}x{dh} {flags}: {got}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            bad.push(format!("{sw}x{sh} -> {dw}x{dh} {flags}"));
        }
    }
    assert_eq!(VECTORS.len(), 90);
    assert!(bad.is_empty(), "{} of {} vectors differ: {bad:?}", bad.len(), VECTORS.len());
}

#[test]
fn ffmpeg_vectors_serial() {
    // The same bytes when the rows run on the calling thread only.
    let src = synthetic(641, 361);
    for &(sw, sh, dw, dh, flags, want) in VECTORS.iter().filter(|v| (v.0, v.1) == (641, 361)) {
        let got = crate::ff::scale::serially(|| md5_of(&run(&src, dw, dh, algo(flags))));
        assert_eq!(got, want, "{sw}x{sh} -> {dw}x{dh} {flags}");
    }
}

#[test]
fn uniform_black() {
    let (w, h) = (3840, 2160);
    let src = Yuv { w, h, y: vec![16; w * h], u: vec![128; (w / 2) * (h / 2)], v: vec![128; (w / 2) * (h / 2)] };
    let out = run(&src, 160, 90, Algo::Bicubic);
    assert_eq!(md5_of(&out), "d82ca20fe07457d0a6d2bb0e52dfb872");
    let mean = out.y.iter().map(|&x| x as f64).sum::<f64>() / out.y.len() as f64;
    assert!((mean - 15.0667).abs() < 1e-4, "luma mean {mean}");
}

#[test]
fn out_of_scope() {
    // 256 taps or more: a 3840-sample row squeezed into 8 needs 1 + 4·480 bicubic taps.
    assert!(plan(3840, 2160, 8, 8, Algo::Bicubic, false).is_none());
    assert!(plan(0, 10, 10, 10, Algo::Bicubic, false).is_none());
    assert!(plan(10, 10, 10, 0, Algo::Bicubic, false).is_none());
}

#[test]
fn identity_and_tiny_sizes() {
    let src = synthetic(37, 23);
    for a in [Algo::Bicubic, Algo::Bilinear, Algo::Lanczos, Algo::Area, Algo::Point] {
        let out = run(&src, 37, 23, a);
        assert_eq!((out.y, out.u, out.v), (src.y.clone(), src.u.clone(), src.v.clone()), "{a:?}");
        for (dw, dh) in [(1, 1), (2, 1), (1, 3), (3, 2), (74, 46)] {
            let o = run(&src, dw, dh, a);
            assert_eq!((o.y.len(), o.u.len()), (dw * dh, dw.div_ceil(2) * dh.div_ceil(2)));
        }
    }
}

#[test]
fn simd_matches_scalar() {
    // Every SIMD path against the scalar passes, on sizes that leave odd tails and hit both
    // picture edges, with noise so that no coefficient sum hides a lane mistake.
    let mut isas = vec![isa()];
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        isas.push(Isa::Avx2);
    }
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rnd = |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let sizes: [(usize, usize); 9] = [(1, 1), (2, 3), (5, 7), (17, 9), (33, 31), (64, 36), (101, 57), (640, 360), (1283, 721)];
    let algos = [Algo::Bicubic, Algo::Bilinear, Algo::Lanczos, Algo::Area, Algo::Point];
    for &(sw, sh) in &sizes {
        let (cw, ch) = (sw.div_ceil(2), sh.div_ceil(2));
        let src = Yuv {
            w: sw,
            h: sh,
            y: (0..sw * sh).map(|_| rnd(256) as u8).collect(),
            u: (0..cw * ch).map(|_| rnd(256) as u8).collect(),
            v: (0..cw * ch).map(|_| rnd(256) as u8).collect(),
        };
        for _ in 0..12 {
            let (dw, dh) = (1 + rnd(2 * sw + 40), 1 + rnd(2 * sh + 40));
            let a = algos[rnd(algos.len())];
            let Some(p) = plan(sw, sh, dw, dh, a, false) else { continue };
            let want = scale_planes_with(Isa::Scalar, &src.planes(), &p);
            for &i in &isas {
                let got = scale_planes_with(i, &src.planes(), &p);
                assert!(got.y == want.y && got.u == want.u && got.v == want.v, "{i:?} {sw}x{sh} -> {dw}x{dh} {a:?}");
            }
        }
    }
}

#[test]
fn box8_matches_scalar() {
    // Integer 8x area downscales take the box path (psadbw / paddl); odd sizes leave a tail.
    let mut isas = vec![isa()];
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        isas.push(Isa::Avx2);
    }
    for (sw, sh, dw, dh) in [(640, 360, 80, 45), (1288, 720, 161, 90), (3840, 2160, 480, 270), (200, 104, 25, 13)] {
        let src = synthetic(sw, sh);
        let p = plan(sw, sh, dw, dh, Algo::Area, false).unwrap();
        assert!(p.luma_h.box8.is_some(), "{sw}x{sh} -> {dw}x{dh}");
        let want = scale_planes_with(Isa::Scalar, &src.planes(), &p);
        for &i in &isas {
            let got = scale_planes_with(i, &src.planes(), &p);
            assert!(got.y == want.y && got.u == want.u && got.v == want.v, "{i:?} {sw}x{sh} -> {dw}x{dh}");
        }
    }
}

#[test]
fn deep_simd_matches_scalar() {
    // 9 to 12-bit sources: every SIMD path against the scalar one.
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut rnd = |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let mut isas = vec![];
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            isas.push(Isa::Avx2);
        }
        if std::arch::is_x86_feature_detected!("avx512bw") && std::arch::is_x86_feature_detected!("avx512f") {
            isas.push(Isa::Avx512);
        }
    }
    #[cfg(target_arch = "aarch64")]
    isas.push(Isa::Neon);
    for &(sw, sh, depth) in &[(33usize, 17usize, 10u32), (640, 360, 10), (101, 57, 12), (64, 36, 9), (1283, 723, 10), (777, 433, 12)] {
        let (cw, ch) = (sw.div_ceil(2), sh.div_ceil(2));
        let mx = 1usize << depth;
        let y: Vec<u16> = (0..sw * sh).map(|_| rnd(mx) as u16).collect();
        let u: Vec<u16> = (0..cw * ch).map(|_| rnd(mx) as u16).collect();
        let v: Vec<u16> = (0..cw * ch).map(|_| rnd(mx) as u16).collect();
        let hi = crate::media::frame::Hi { y: &y, u: &u, v: &v, sy: sw, suv: cw, depth };
        let p = Planes { w: sw, h: sh, y: &[], u: &[], v: &[], sy: sw, suv: cw, a: None, hi: Some(hi) };
        assert!(handles(&p));
        // 4 taps (bicubic up, bilinear by 2), 6 to 12, and the 32-, 40- and 48-tap filters of
        // 4K-to-thumbnail downscales (bicubic by 8, 10, 12).
        let cases = [
            (sw / 3 + 1, sh / 2 + 1, Algo::Bicubic),
            (sw * 2, sh * 2, Algo::Lanczos),
            (sw / 5 + 1, sh / 5 + 1, Algo::Area),
            (sw * 3 / 2, sh * 3 / 2, Algo::Bicubic),
            (sw / 2 + 1, sh / 2 + 1, Algo::Bilinear),
            (sw / 8 + 1, sh / 8 + 1, Algo::Bicubic),
            (sw / 10 + 1, sh / 10 + 1, Algo::Bicubic),
            (sw / 12 + 1, sh / 12 + 1, Algo::Lanczos),
        ];
        for (dw, dh, a) in cases {
            let Some(pl) = plan(sw, sh, dw, dh, a, false) else { continue };
            let want = scale_planes_with(Isa::Scalar, &p, &pl);
            for &i in &isas {
                let got = scale_planes_with(i, &p, &pl);
                assert!(got.y == want.y && got.u == want.u && got.v == want.v, "{i:?} {sw}x{sh}@{depth} -> {dw}x{dh} {a:?}");
            }
        }
    }
}

/// 9 to 12-bit sources scaled to 8-bit yuv420p, measured black-box with FFmpeg 8.0.1 (x86-64):
/// `ffmpeg -f rawvideo -pix_fmt yuv420pNNle -s 641x361 -i in.yuv -vf scale=W:H:flags=K
/// -pix_fmt yuv420p -f rawvideo -`, on the frame of [`deep_synthetic`].
/// (depth, output w, h, flags, MD5 of the yuv420p output).
const DEEP_VECTORS: &[(u32, usize, usize, &str, &str)] = &[
    (10, 160, 90, "bicubic", "06fd621d5dc0b25962825c22f6aaf260"),
    (10, 160, 90, "bilinear", "c7e6e9df24dd263fa71f68aa6452369b"),
    (10, 160, 90, "lanczos", "f8e11ddd32b02cb2045b27b8772d124f"),
    (10, 160, 90, "area", "9173cf4f08844c127174c66af6c84e4d"),
    (10, 160, 90, "neighbor", "d2309c00f317bdd47e4f97ee480d60b1"),
    (10, 320, 180, "bicubic", "a5d22bd9e26362cdd06197d0943f2dc4"),
    (10, 320, 180, "bilinear", "38bb551498b2e80cc3658f0ada5fcbcd"),
    (10, 320, 180, "lanczos", "dad4f5822c492a804dda3c5e60cb96e6"),
    (10, 320, 180, "area", "46161c0a0d74279c049806d6d9c85476"),
    (10, 320, 180, "neighbor", "2686b4392c7974a738b0d4d36a7105fe"),
    (10, 1281, 721, "bicubic", "82b01dca1efe6f7da15391077332f989"),
    (10, 1281, 721, "bilinear", "d8fa2c76e07829aef03a897c3c49c290"),
    (10, 1281, 721, "lanczos", "b8f285356ad4b33e5533641b5311c351"),
    (10, 1281, 721, "area", "dff37ec9960b0b410fa24f52ed9eba5b"),
    (10, 1281, 721, "neighbor", "89dacfc2a2ed3082e6656b26c2b5831a"),
    (12, 320, 180, "bicubic", "0bef09de99c1ddf40b9b9adcbc821fac"),
    (12, 320, 180, "bilinear", "861e65e1da268e5764784c37428e2366"),
    (12, 320, 180, "lanczos", "86913085b8dd9192d4083eeb7dcb6535"),
    (12, 320, 180, "area", "f4775577ea029e64f0ce8a6b12157a49"),
    (12, 320, 180, "neighbor", "1d05d48f25f93cc91adb0cbe364363c9"),
    (12, 1281, 721, "bicubic", "edc3043e4599ab5028e1e0291e5c171b"),
    (12, 1281, 721, "bilinear", "e4010036993f43638f14868a56b9a5f8"),
    (12, 1281, 721, "lanczos", "9ef3631a59bed9c8d261a0074007ff71"),
    (12, 1281, 721, "area", "595e0a4f0a549ec5c4047d216224c344"),
    (12, 1281, 721, "neighbor", "19e018e2cf430eea64c1aba322f527e1"),
    (9, 320, 180, "bicubic", "112957a1d6681edf1fa8b21e40373ef5"),
    (9, 320, 180, "bilinear", "4a94132a00a972a5f36ec4baf4f22099"),
    (9, 320, 180, "lanczos", "0ae2466b6e050668626e5c2ff091d26a"),
    (9, 320, 180, "area", "dfc3810b9708d3335fc34cd96731cdef"),
    (9, 320, 180, "neighbor", "9bdf70c92b3b15a56d04d58d767137ad"),
    (9, 1281, 721, "bicubic", "160a3d20145e89b4b559d69534da5f43"),
    (9, 1281, 721, "bilinear", "29c4d961f6df3a373c1178eb5d14a2f8"),
    (9, 1281, 721, "lanczos", "595fa5d0369eae186d6d39ddd428f9df"),
    (9, 1281, 721, "area", "890e4096d327c50a3012b55185c57e8c"),
    (9, 1281, 721, "neighbor", "45107776b86080afc47a991e2924ae7a"),
];

/// A deep 4:2:0 frame: Y = (13i + 7j + 37·((i·j) mod 11)), U = 5i + 3j, V = max − 3i − j,
/// all modulo 2^depth.
fn deep_synthetic(w: usize, h: usize, depth: u32) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    let m = 1i64 << depth;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y = (0..h).flat_map(|j| (0..w).map(move |i| ((13 * i + 7 * j + 37 * ((i * j) % 11)) as i64 % m) as u16)).collect();
    let u = (0..ch).flat_map(|j| (0..cw).map(move |i| ((5 * i + 3 * j) as i64 % m) as u16)).collect();
    let v = (0..ch).flat_map(|j| (0..cw).map(move |i| (m - 1 - 3 * i as i64 - j as i64).rem_euclid(m) as u16)).collect();
    (y, u, v)
}

#[test]
fn deep_vectors() {
    let (w, h) = (641, 361);
    let mut bad = Vec::new();
    for &(depth, dw, dh, flags, want) in DEEP_VECTORS {
        let (y, u, v) = deep_synthetic(w, h, depth);
        let hi = crate::media::frame::Hi { y: &y, u: &u, v: &v, sy: w, suv: w.div_ceil(2), depth };
        let p = Planes { w, h, y: &[], u: &[], v: &[], sy: w, suv: w.div_ceil(2), a: None, hi: Some(hi) };
        let got = md5_of(&scale_planes(&p, &plan(w, h, dw, dh, algo(flags), false).unwrap()));
        eprintln!("{} {depth}-bit {w}x{h} -> {dw}x{dh} {flags}: {got}", if got == want { "PASS" } else { "FAIL" });
        if got != want {
            bad.push(format!("{depth}-bit -> {dw}x{dh} {flags}"));
        }
    }
    assert_eq!(DEEP_VECTORS.len(), 35);
    assert!(bad.is_empty(), "{} of {} deep vectors differ: {bad:?}", bad.len(), DEEP_VECTORS.len());
}

#[test]
#[ignore = "timing: cargo test --release --lib scaler_cr::tests::bench -- --ignored --nocapture"]
fn bench() {
    // Scaler-only time per 4K frame on the calling thread, per case and ISA.
    let src = synthetic(3840, 2160);
    let mut isas = vec![Isa::Scalar, isa()];
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        isas.insert(1, Isa::Avx2);
    }
    for (dw, dh, a) in [(320, 180, Algo::Bicubic), (480, 270, Algo::Area), (400, 226, Algo::Bilinear), (640, 360, Algo::Lanczos), (1920, 1080, Algo::Bicubic)] {
        let p = plan(3840, 2160, dw, dh, a, false).unwrap();
        let taps = (p.luma_h.taps, p.luma_v.taps, p.chroma_h.taps, p.chroma_v.taps);
        for &i in &isas {
            let n = 20;
            let t = std::time::Instant::now();
            crate::ff::scale::serially(|| {
                for _ in 0..n {
                    std::hint::black_box(scale_planes_with(i, &src.planes(), &p));
                }
            });
            eprintln!("{dw}x{dh} {a:?} taps {taps:?} {i:?}: {:.2} ms/frame", t.elapsed().as_secs_f64() * 1e3 / n as f64);
        }
    }
}

#[test]
#[ignore = "timing: cargo test --release --lib scaler_cr::tests::bench_deep -- --ignored --nocapture"]
fn bench_deep() {
    // Scaler-only time per 10-bit 4K frame on the calling thread, per case and ISA.
    let (w, h) = (3840, 2160);
    let (y, u, v) = deep_synthetic(w, h, 10);
    let hi = crate::media::frame::Hi { y: &y, u: &u, v: &v, sy: w, suv: w / 2, depth: 10 };
    let src = Planes { w, h, y: &[], u: &[], v: &[], sy: w, suv: w / 2, a: None, hi: Some(hi) };
    let mut isas = vec![Isa::Scalar, isa()];
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && isa() != Isa::Avx2 {
        isas.insert(1, Isa::Avx2);
    }
    // BENCH_ISA=scalar|avx2|avx512 and BENCH_CASE=N pick one (for `perf stat` counters).
    if let Ok(b) = std::env::var("BENCH_ISA") {
        isas.retain(|i| format!("{i:?}").eq_ignore_ascii_case(&b));
    }
    let only: Option<usize> = std::env::var("BENCH_CASE").ok().and_then(|v| v.parse().ok());
    let cases = [(480, 270, Algo::Bicubic), (320, 180, Algo::Bicubic), (400, 226, Algo::Bicubic), (1920, 1080, Algo::Bicubic), (5760, 3240, Algo::Bicubic)];
    for (k, &(dw, dh, a)) in cases.iter().enumerate() {
        if only.is_some_and(|o| o != k) {
            continue;
        }
        let p = plan(w, h, dw, dh, a, false).unwrap();
        let taps = (p.luma_h.taps, p.luma_v.taps, p.chroma_h.taps, p.chroma_v.taps);
        for &i in &isas {
            // The fastest of 15 frames: a busy host only ever adds time.
            let best = (0..15)
                .map(|_| {
                    let t = std::time::Instant::now();
                    crate::ff::scale::serially(|| std::hint::black_box(scale_planes_with(i, &src, &p)));
                    t.elapsed().as_secs_f64()
                })
                .fold(f64::MAX, f64::min);
            eprintln!("deep {dw}x{dh} {a:?} taps {taps:?} {i:?}: {:.2} ms/frame (best of 15)", best * 1e3);
        }
    }
}
