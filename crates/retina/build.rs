//! Link the C++ runtime that OpenH264 needs statically (`.cargo/config.toml` stops the
//! OpenH264 build from linking it dynamically), so `retina` does not depend on libstdc++.so.
//! Falls back to the shared library when no static one is installed. On macOS the system
//! libc++ is linked; on Windows (MSVC) nothing is added.
//!
//! On Linux and macOS, also build libvpx's VP8 and VP9 decoders and encoders (BSD-3-Clause, the reference decoder,
//! from the `hwcodec-libvpx-src` crate's copy of release 1.15.2) with its own configure and
//! make, and link it statically: it decodes 4K VP9 two to three times faster than the Rust
//! decoders. Windows keeps `rusty_vp9`/`vp9-mt` (libvpx's build there needs Visual Studio
//! projects). `RETINA_NO_LIBVPX=1` skips libvpx anywhere.

use std::path::Path;
use std::process::Command;

fn build_libvpx() {
    println!("cargo:rustc-check-cfg=cfg(retina_libvpx)");
    println!("cargo:rerun-if-env-changed=RETINA_NO_LIBVPX");
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if std::env::var_os("RETINA_NO_LIBVPX").is_some() || env == "msvc" || !(os == "linux" || os == "macos") {
        return;
    }
    // Native builds only: libvpx's configure probes the host compiler.
    if std::env::var("TARGET").ok() != std::env::var("HOST").ok() {
        return;
    }
    let src = hwcodec_libvpx_src::source_dir();
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("libvpx");
    let lib = out.join("libvpx.a");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    // A stamp of the configuration: a build made with other options is redone.
    let stamp = out.join("retina-stamp");
    let want_stamp = format!("{} {arch} vp8+vp9 decoders and encoders, highbitdepth", hwcodec_libvpx_src::VERSION);
    if !lib.exists() || std::fs::read_to_string(&stamp).ok().as_deref() != Some(want_stamp.as_str()) {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        let mut args: Vec<String> = [
            "--enable-vp8-encoder",
            "--enable-vp8-decoder",
            "--enable-vp9-encoder",
            "--enable-vp9-decoder",
            "--enable-vp9-highbitdepth",
            "--disable-examples",
            "--disable-tools",
            "--disable-docs",
            "--disable-unit-tests",
            "--disable-install-docs",
            "--disable-install-bins",
            "--disable-libyuv",
            "--disable-webm-io",
            "--enable-pic",
            "--enable-static",
            "--disable-shared",
            "--enable-runtime-cpu-detect",
            "--enable-multithread",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if arch == "x86_64" {
            args.push("--as=nasm".into());
        }
        let run = |cmd: &mut Command, what: &str| {
            let o = cmd.output().unwrap_or_else(|e| panic!("libvpx {what}: cannot run it ({e}); set RETINA_NO_LIBVPX=1 to build without libvpx"));
            if !o.status.success() {
                panic!(
                    "libvpx {what} failed (set RETINA_NO_LIBVPX=1 to build without libvpx):\n{}\n{}",
                    String::from_utf8_lossy(&o.stdout).lines().rev().take(20).collect::<Vec<_>>().join("\n"),
                    String::from_utf8_lossy(&o.stderr)
                );
            }
        };
        run(Command::new("sh").arg(src.join("configure")).args(&args).current_dir(&out), "configure");
        let jobs = std::env::var("NUM_JOBS").unwrap_or_else(|_| "4".into());
        run(Command::new("make").arg(format!("-j{jobs}")).arg("libvpx.a").current_dir(&out), "make");
        std::fs::write(&stamp, &want_stamp).unwrap();
    }
    // Frame-threaded VP8 over libvpx's decoder (third_party/vp8ft): a modified copy of its
    // decodeframe.c and Retina's scheduler, built against libvpx's headers and generated
    // configuration, linked before libvpx (it uses libvpx's other objects).
    println!("cargo:rerun-if-changed=third_party/vp8ft");
    let mut b = cc::Build::new();
    b.include(&src).include(src.join("vp8/decoder")).include(&out).include("third_party/vp8ft").opt_level(3).warnings(false);
    b.file("third_party/vp8ft/vp8ft_frame.c")
        .file("third_party/vp8ft/vp8ft_modes.c")
        .file("third_party/vp8ft/vp8ft_tokens.c")
        .file("third_party/vp8ft/rt_vp8ft.c");
    b.compile("retina_vp8ft");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=vpx");
    println!("cargo:rustc-cfg=retina_libvpx");
    if os == "linux" {
        println!("cargo:rustc-link-lib=dylib=pthread");
    }
}

/// The VisualOn AAC encoder (Apache-2.0, vendor/vo-aacenc) and Retina's C interface to it,
/// compiled into a static library on every target (portable C, no assembly).
fn build_aacenc() {
    let dir = Path::new("vendor/vo-aacenc");
    println!("cargo:rerun-if-changed=vendor/vo-aacenc");
    let mut b = cc::Build::new();
    b.include(dir.join("common/include")).include(dir.join("aacenc/inc")).include(dir.join("aacenc/basic_op")).warnings(false).opt_level(2);
    b.define("__unused", if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") { "" } else { "__attribute__((unused))" });
    b.file(dir.join("common/cmnMemory.c")).file(dir.join("retina_aac.c"));
    for sub in ["aacenc/src", "aacenc/basic_op"] {
        let mut files: Vec<_> =
            std::fs::read_dir(dir.join(sub)).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "c")).collect();
        files.sort();
        b.files(files);
    }
    b.compile("voaacenc");
}

/// libavc (H.264) and libhevc (HEVC) decoders from Android (Apache-2.0, vendored in
/// `third_party/`), with Retina's C wrappers. x86-64 and AArch64, Linux and macOS (their threads
/// are POSIX). On AArch64 with their NEON assembly and intrinsics (`sources_aarch64.json`, the
/// list their CMake builds); on macOS the assembly is translated to Apple's syntax and ABI first
/// (`apple_asm`; upstream keeps the generic C there, `DARWIN`). Every SIMD file gets only the instruction set
/// its name says (SSE4.2 for the SSSE3 and SSE4.2 ones, AVX2); the decoders pick a level at run
/// time (`SET_PROCESSOR`), so the binary still runs on any x86-64. `RETINA_NO_ITTIAM=1` builds without them (OpenH264 and rust_h265 then).
fn build_ittiam() {
    println!("cargo:rustc-check-cfg=cfg(retina_ittiam)");
    println!("cargo:rerun-if-env-changed=RETINA_NO_ITTIAM");
    println!("cargo:rerun-if-changed=third_party");
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let arm = arch == "aarch64";
    if std::env::var_os("RETINA_NO_ITTIAM").is_some() || env == "msvc" || !(arch == "x86_64" || arm) || !(os == "linux" || os == "macos") {
        return;
    }
    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("third_party");
    // libhevc's copy of the ithread helpers gets other names: both libraries define them.
    let ithread = [
        "cond_destroy",
        "cond_init",
        "cond_signal",
        "cond_wait",
        "create",
        "exit",
        "get_cond_struct_size",
        "get_handle_size",
        "get_mutex_lock_size",
        "get_mutex_struct_size",
        "get_sem_struct_size",
        "join",
        "msleep",
        "mutex_destroy",
        "mutex_init",
        "mutex_lock",
        "mutex_unlock",
        "sem_destroy",
        "sem_init",
        "sem_post",
        "sem_wait",
        "set_affinity",
        "sleep",
        "usleep",
        "yield",
    ];
    let mut v3 = 0;
    let arm_defines = |hevc: bool| {
        // No `DARWIN`: on macOS too the selectors take the NEON functions (the assembly is
        // translated to Apple's syntax and ABI, see `apple_asm`).
        let mut d = vec![("ARMV8", None), ("DEFAULT_ARCH", Some("D_ARCH_ARMV8_GENERIC"))];
        if hevc {
            d.push(("ENABLE_NEON", None));
        }
        if hevc {
            d.push(("ENABLE_MAIN_REXT_PROFILE", None));
        }
        d
    };
    for (lib, defines, wrapper) in [
        (
            "libavc",
            vec![("X86", None), ("X86_LINUX", Some("1")), ("DEFAULT_ARCH", Some("D_ARCH_X86_SSE42"))],
            &["retina_avc.c", "retina_avc_mt.c", "retina_avc_simd.c"][..],
        ),
        (
            "libhevc",
            vec![
                ("X86", None),
                ("X86_LINUX", Some("1")),
                ("DEFAULT_ARCH", Some("D_ARCH_X86_SSE42")),
                ("DISABLE_AVX2", None),
                ("ENABLE_MAIN_REXT_PROFILE", None),
            ],
            &["retina_hevc.c", "retina_hevc_mt.c"][..],
        ),
    ] {
        let dir = root.join(lib);
        let list = std::fs::read_to_string(dir.join("sources.json")).expect("third_party sources.json");
        let mut files: Vec<String> = list.split('"').filter(|s| s.ends_with(".c")).map(String::from).collect();
        let defines = if arm { arm_defines(lib == "libhevc") } else { defines };
        if arm {
            // The x86 sources out, the AArch64 ones in.
            files.retain(|f| !f.contains("/x86/"));
            let more = std::fs::read_to_string(dir.join("sources_aarch64.json")).expect("third_party sources_aarch64.json");
            files.extend(more.split('"').filter(|s| s.ends_with(".c") || s.ends_with(".s")).map(String::from));
        }
        let mut incs: Vec<std::path::PathBuf> = files.iter().filter_map(|f| Path::new(f).parent().map(|p| dir.join(p))).collect();
        if arm {
            // Every AArch64 directory, also those whose sources macOS leaves out (their headers,
            // such as the platform macros, are still needed).
            let more = std::fs::read_to_string(dir.join("sources_aarch64.json")).unwrap_or_default();
            incs.extend(more.split('"').filter(|s| s.contains('/')).filter_map(|f| Path::new(f).parent().map(|p| dir.join(p))));
        }
        incs.push(dir.join("common"));
        if lib == "libavc" {
            incs.push(dir.join("common/mvc"));
        }
        incs.sort();
        incs.dedup();
        let group = |f: &str| {
            if f.contains("avx2") {
                "avx2"
            } else if f.contains("sse42") {
                "sse42"
            } else if f.contains("ssse3") {
                "ssse3"
            } else {
                "generic"
            }
        };
        for g in ["generic", "ssse3", "sse42", "avx2"] {
            if arm && g != "generic" {
                continue;
            }
            let part: Vec<&String> = files.iter().filter(|f| group(f) == g).collect();
            let wrapper_here = g == "generic";
            if part.is_empty() && !wrapper_here {
                continue;
            }
            let mut b = cc::Build::new();
            b.warnings(false).opt_level(3).includes(&incs).include(&root);
            for (k, v) in &defines {
                b.define(k, *v);
            }
            if lib == "libhevc" {
                for f in ithread {
                    b.define(&format!("ithread_{f}"), Some(format!("ihevc_ithread_{f}").as_str()));
                }
            }
            match g {
                // libhevc's "ssse3" files use SSE4.1 instructions too: the run-time choice
                // (Rust side) never selects a level below SSE4.2 except the generic C.
                "ssse3" | "sse42" => {
                    b.flag("-msse4.2");
                }
                "avx2" => {
                    b.flag("-mavx2").flag("-mfma");
                }
                _ if arm => {
                    b.flag_if_supported("-march=armv8-a");
                }
                _ => {}
            }
            for f in part {
                if os == "macos" && f.ends_with(".s") {
                    b.file(apple_asm(&dir.join(f), lib));
                } else {
                    b.file(dir.join(f));
                }
            }
            if wrapper_here {
                for w in wrapper {
                    b.file(root.join(w));
                }
                if arm && os == "macos" {
                    b.define(if lib == "libavc" { "RETINA_SHIM_AVC" } else { "RETINA_SHIM_HEVC" }, None);
                    b.file(root.join("retina_arm_apple.c"));
                }
            }
            b.compile(&format!("retina_{lib}_{g}"));
        }
        // A second copy built for x86-64-v3 (AVX2, BMI2, FMA, LZCNT, MOVBE in the C code too),
        // every global symbol prefixed `v3_`; the Rust side picks it when the CPU has them.
        let out = Path::new(&std::env::var("OUT_DIR").unwrap()).to_path_buf();
        let names = if arm { None } else { v3_names(&out, lib) };
        match names {
            Some(header) if std::env::var_os("RETINA_NO_V3").is_none() => {
                let mut b = cc::Build::new();
                b.warnings(false).opt_level(3).includes(&incs).include(&root);
                for (k, v) in &defines {
                    b.define(k, *v);
                }
                if lib == "libhevc" {
                    for f in ithread {
                        b.define(&format!("ithread_{f}"), Some(format!("ihevc_ithread_{f}").as_str()));
                    }
                }
                b.flag("-march=x86-64-v3").flag("-include").flag(header.to_str().unwrap());
                for f in &files {
                    b.file(dir.join(f));
                }
                for w in wrapper {
                    b.file(root.join(w));
                }
                b.compile(&format!("retina_{lib}_v3"));
                v3 += 1;
            }
            _ => {}
        }
    }
    println!("cargo:rustc-check-cfg=cfg(retina_ittiam_v3)");
    println!("cargo:rerun-if-env-changed=RETINA_NO_V3");
    if v3 == 2 {
        println!("cargo:rustc-cfg=retina_ittiam_v3");
    }
    println!("cargo:rustc-cfg=retina_ittiam");
    if os == "linux" {
        println!("cargo:rustc-link-lib=dylib=pthread");
    }
}

/// libavc/libhevc NEON functions whose stack arguments sit at other offsets under Apple's arm64
/// ABI than under AAPCS64: their assembly is renamed `<name>_aapcs` and
/// `third_party/retina_arm_apple.c` calls it with the arguments widened (same list there).
const APPLE_AAPCS_SHIMS: &[&str] = &[
    "ih264_weighted_bi_pred_chroma_av8",
    "ih264_weighted_bi_pred_luma_av8",
    "ihevc_deblk_chroma_horz_av8",
    "ihevc_deblk_chroma_vert_av8",
    "ihevc_sao_band_offset_chroma_av8",
    "ihevc_sao_edge_offset_class0_av8",
    "ihevc_sao_edge_offset_class0_chroma_av8",
    "ihevc_sao_edge_offset_class1_av8",
    "ihevc_sao_edge_offset_class1_chroma_av8",
    "ihevc_sao_edge_offset_class2_av8",
    "ihevc_sao_edge_offset_class2_chroma_av8",
    "ihevc_sao_edge_offset_class3_av8",
    "ihevc_sao_edge_offset_class3_chroma_av8",
    "ihevc_weighted_pred_bi_av8",
    "ihevc_weighted_pred_bi_default_av8",
    "ihevc_weighted_pred_uni_av8",
    "ihevcd_fmt_conv_420sp_to_420p_av8",
    "ihevcd_fmt_conv_420sp_to_420sp_av8",
];

/// One of libavc's or libhevc's AArch64 assembly files (GNU syntax, ELF) rewritten for Apple's
/// assembler (Mach-O) into OUT_DIR; returns the new path. Mach-O symbols take a leading `_`;
/// GOT loads are spelled `sym@GOTPAGE` / `sym@GOTPAGEOFF`; ELF-only directives (`.type`,
/// `.size`, `.extern`, the `.note.*` sections) go; `#if` blocks (BTI/PAC and the Linux property
/// note, never wanted here) go; the macro file is inlined. No register is renamed: none of the
/// files uses x18, which Apple reserves (checked here).
fn apple_asm(src: &Path, lib: &str) -> std::path::PathBuf {
    let text = std::fs::read_to_string(src).unwrap_or_else(|e| panic!("{}: {e}", src.display()));
    // Inline `.include "x.s"` (the macro file next to it).
    let mut lines: Vec<String> = vec![];
    for l in text.lines() {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix(".include") {
            let name = rest.trim().trim_matches('"');
            // Next to the file, or in the library's common assembly directory (the decoder's
            // files include the common macro file through the include path).
            let inc = [
                src.parent().unwrap().to_path_buf(),
                Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("third_party").join(lib).join(if lib == "libavc" {
                    "common/armv8"
                } else {
                    "common/arm64"
                }),
            ]
            .iter()
            .map(|d| d.join(name))
            .find(|p| p.exists())
            .unwrap_or_else(|| panic!("{}: cannot find {name}", src.display()));
            let body = std::fs::read_to_string(&inc).unwrap_or_else(|e| panic!("{}: {e}", inc.display()));
            lines.extend(body.lines().map(String::from));
        } else {
            lines.push(l.to_string());
        }
    }
    // Drop preprocessor blocks and ELF-only directives.
    let mut kept: Vec<String> = vec![];
    let (mut depth, mut in_push) = (0usize, false);
    for l in lines {
        let t = l.trim_start();
        if t.starts_with("#if") {
            depth += 1;
            continue;
        }
        if t.starts_with("#endif") {
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth > 0 || t.starts_with('#') {
            continue;
        }
        if t.starts_with(".pushsection") {
            in_push = true;
            continue;
        }
        if t.starts_with(".popsection") {
            in_push = false;
            continue;
        }
        let code = t.split("//").next().unwrap_or("");
        if in_push || code.starts_with(".type") || code.starts_with(".size") || code.starts_with(".extern") || code.starts_with(".section") {
            continue;
        }
        let lc = code.to_ascii_lowercase();
        let has_x18 = lc.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "x18" || w == "w18");
        assert!(!has_x18, "{}: uses x18/w18, reserved on Apple platforms: {l}", src.display());
        kept.push(l);
    }
    // Symbols to prefix: the file's globals and everything it loads through the GOT.
    let ident = |s: &str| s.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>();
    let mut syms = std::collections::HashSet::new();
    for l in &kept {
        let t = l.trim_start();
        for d in [".global", ".globl"] {
            if let Some(r) = t.strip_prefix(d) {
                if r.starts_with(char::is_whitespace) {
                    syms.insert(ident(r.trim_start()));
                }
            }
        }
        let mut r = l.as_str();
        while let Some(i) = r.find(":got:") {
            r = &r[i + 5..];
            syms.insert(ident(r));
        }
    }
    syms.remove("");
    let rename = |w: &str| -> Option<String> {
        if !syms.contains(w) {
            return None;
        }
        Some(if APPLE_AAPCS_SHIMS.contains(&w) { format!("_{w}_aapcs") } else { format!("_{w}") })
    };
    let mut out = String::new();
    for l in &kept {
        // Prefix whole identifiers outside comments.
        let (code, comment) = match l.find("//") {
            Some(i) => (&l[..i], &l[i..]),
            None => (l.as_str(), ""),
        };
        let mut s = String::new();
        let mut word = String::new();
        let flush = |word: &mut String, s: &mut String| {
            if !word.is_empty() {
                s.push_str(&rename(word).unwrap_or_else(|| word.clone()));
                word.clear();
            }
        };
        for c in code.chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                word.push(c);
            } else {
                flush(&mut word, &mut s);
                s.push(c);
            }
        }
        flush(&mut word, &mut s);
        // GOT relocations: `:got:_x` -> `_x@GOTPAGE`, `#:got_lo12:_x` -> `_x@GOTPAGEOFF`.
        for (elf, mach) in [("#:got_lo12:", "@GOTPAGEOFF"), (":got_lo12:", "@GOTPAGEOFF"), (":got:", "@GOTPAGE")] {
            while let Some(i) = s.find(elf) {
                let rest = &s[i + elf.len()..];
                let name = ident(rest);
                s = format!("{}{name}{mach}{}", &s[..i], &rest[name.len()..]);
            }
        }
        out.push_str(&s);
        out.push_str(comment);
        out.push('\n');
    }
    let dir = Path::new(&std::env::var("OUT_DIR").unwrap()).join("apple_asm").join(lib);
    std::fs::create_dir_all(&dir).unwrap();
    let dst = dir.join(src.file_name().unwrap());
    std::fs::write(&dst, out).unwrap();
    dst
}

/// The global symbols of `lib`'s archives just built (with `nm`), as a header that renames each
/// one to `v3_` + its name. None when `nm` is missing or fails.
fn v3_names(out: &Path, lib: &str) -> Option<std::path::PathBuf> {
    let mac = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");
    let mut names = std::collections::BTreeSet::new();
    for g in ["generic", "ssse3", "sse42", "avx2"] {
        let a = out.join(format!("libretina_{lib}_{g}.a"));
        if !a.exists() {
            continue;
        }
        let o = Command::new("nm").arg("-g").arg("--defined-only").arg(&a).output().ok()?;
        if !o.status.success() {
            return None;
        }
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            let p: Vec<&str> = l.split_whitespace().collect();
            if p.len() == 3 && p[1].len() == 1 && p[1].chars().all(|c| c.is_ascii_uppercase()) {
                let n = if mac { p[2].strip_prefix('_').unwrap_or(p[2]) } else { p[2] };
                if n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !n.is_empty() {
                    names.insert(n.to_string());
                }
            }
        }
    }
    if names.len() < 50 {
        return None;
    }
    let h = out.join(format!("{lib}_v3_names.h"));
    let body: String = names.iter().map(|n| format!("#define {n} v3_{n}\n")).collect();
    std::fs::write(&h, body).ok()?;
    Some(h)
}

/// dav1d 1.5.4 (BSD-2-Clause, VideoLAN; the `hwcodec-dav1d-src` crate's copy), the AV1 decoder
/// FFmpeg uses, built without meson: the configuration meson would write (`config.h`,
/// `config.asm`), the C sources (the templates once per bit depth) and the x86-64 assembly with
/// nasm. rav1d (a Rust port that links the same assembly) stays in the binary for parsing and
/// as the fallback, so every global symbol of this build is renamed `dav1d_*` ->
/// `rt_dav1d_*` (objcopy). Linux x86-64 only for now; `RETINA_NO_DAV1D=1` skips it.
fn build_dav1d() {
    println!("cargo:rustc-check-cfg=cfg(retina_dav1d)");
    println!("cargo:rerun-if-env-changed=RETINA_NO_DAV1D");
    println!("cargo:rerun-if-changed=third_party/rt_dav1d.c");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if std::env::var_os("RETINA_NO_DAV1D").is_some() || os != "linux" || arch != "x86_64" {
        return;
    }
    let tool = |name: &str| Command::new(name).arg("--version").output().is_ok_and(|o| o.status.success());
    let nasm = std::env::var("NASM").unwrap_or_else(|_| "nasm".into());
    if !tool(&nasm) || !tool("objcopy") || !tool("nm") {
        println!("cargo:warning=dav1d not built (needs nasm, objcopy and nm): AV1 uses rav1d");
        return;
    }
    let src = hwcodec_dav1d_src::source_dir();
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("dav1d");
    std::fs::create_dir_all(&out).unwrap();
    // config.h as meson writes it for x86-64 Linux, release (TRIM_DSP_FUNCTIONS: the C versions
    // of functions every x86-64 CPU has in assembly are left out).
    let config_h = [
        ("ARCH_AARCH64", 0),
        ("ARCH_ARM", 0),
        ("ARCH_LOONGARCH", 0),
        ("ARCH_LOONGARCH32", 0),
        ("ARCH_LOONGARCH64", 0),
        ("ARCH_PPC64LE", 0),
        ("ARCH_RISCV", 0),
        ("ARCH_RV32", 0),
        ("ARCH_RV64", 0),
        ("ARCH_X86", 1),
        ("ARCH_X86_32", 0),
        ("ARCH_X86_64", 1),
        ("CONFIG_16BPC", 1),
        ("CONFIG_8BPC", 1),
        ("CONFIG_LOG", 0),
        ("ENDIANNESS_BIG", 0),
        ("HAVE_ASM", 1),
        ("HAVE_AS_FUNC", 0),
        ("HAVE_C11_GENERIC", 1),
        ("HAVE_CLOCK_GETTIME", 1),
        ("HAVE_DLSYM", 1),
        ("HAVE_GETAUXVAL", 1),
        ("HAVE_ELF_AUX_INFO", 0),
        ("HAVE_IO_H", 0),
        ("HAVE_MEMALIGN", 1),
        ("HAVE_ALIGNED_ALLOC", 1),
        ("HAVE_POSIX_MEMALIGN", 1),
        ("HAVE_PTHREAD_GETAFFINITY_NP", 1),
        ("HAVE_PTHREAD_SETAFFINITY_NP", 1),
        ("HAVE_PTHREAD_NP_H", 0),
        ("HAVE_PTHREAD_SETNAME_NP", 1),
        ("HAVE_PTHREAD_SET_NAME_NP", 0),
        ("HAVE_SIGACTION", 1),
        ("HAVE_SYS_TYPES_H", 1),
        ("HAVE_UNISTD_H", 1),
        ("TRIM_DSP_FUNCTIONS", 1),
    ]
    .iter()
    .map(|(k, v)| format!("#define {k} {v}\n"))
    .collect::<String>();
    std::fs::write(out.join("config.h"), format!("/* Retina: dav1d's config.h for x86-64 Linux. */\n#pragma once\n{config_h}")).unwrap();
    std::fs::write(
        out.join("config.asm"),
        "; Retina: dav1d's config.asm for x86-64 ELF\n%define ARCH_X86_64 1\n%define ARCH_X86_32 0\n%define PIC 1\n%define STACK_ALIGNMENT 16\n%define FORCE_VEX_ENCODING 0\n%define private_prefix dav1d\n",
    )
    .unwrap();
    std::fs::write(out.join("vcs_version.h"), format!("#define DAV1D_VERSION \"{}\"\n", hwcodec_dav1d_src::VERSION)).unwrap();
    let s = src.join("src");
    let base = |b: &mut cc::Build| {
        b.include(&out).include(&src).include(src.join("include/dav1d")).include(src.join("include"));
        b.define("_GNU_SOURCE", None).flag("-std=c11").flag("-fvisibility=hidden").flag("-fomit-frame-pointer").flag("-ffast-math");
        b.opt_level(3).warnings(false).cargo_metadata(false);
    };
    let common = [
        "cdf.c",
        "cpu.c",
        "ctx.c",
        "data.c",
        "decode.c",
        "dequant_tables.c",
        "getbits.c",
        "intra_edge.c",
        "itx_1d.c",
        "lf_mask.c",
        "lib.c",
        "log.c",
        "mem.c",
        "msac.c",
        "obu.c",
        "pal.c",
        "picture.c",
        "qm.c",
        "ref.c",
        "refmvs.c",
        "scan.c",
        "tables.c",
        "thread_task.c",
        "warpmv.c",
        "wedge.c",
        "x86/cpu.c",
    ];
    let tmpl = [
        "cdef_apply_tmpl.c",
        "cdef_tmpl.c",
        "fg_apply_tmpl.c",
        "filmgrain_tmpl.c",
        "ipred_prepare_tmpl.c",
        "ipred_tmpl.c",
        "itx_tmpl.c",
        "lf_apply_tmpl.c",
        "loopfilter_tmpl.c",
        "looprestoration_tmpl.c",
        "lr_apply_tmpl.c",
        "mc_tmpl.c",
        "recon_tmpl.c",
    ];
    let mut objs: Vec<std::path::PathBuf> = vec![];
    let mut b = cc::Build::new();
    base(&mut b);
    b.out_dir(out.join("c")).files(common.iter().map(|f| s.join(f)));
    objs.extend(b.compile_intermediates());
    for bd in ["8", "16"] {
        let mut b = cc::Build::new();
        base(&mut b);
        b.out_dir(out.join(format!("c{bd}"))).define("BITDEPTH", bd).files(tmpl.iter().map(|f| s.join(f)));
        objs.extend(b.compile_intermediates());
    }
    let asm = [
        "cpuid",
        "msac",
        "pal",
        "refmvs",
        "itx_avx512",
        "cdef_avx2",
        "itx_avx2",
        "cdef_sse",
        "itx_sse",
        "cdef_avx512",
        "filmgrain_avx512",
        "ipred_avx512",
        "loopfilter_avx512",
        "looprestoration_avx512",
        "mc_avx512",
        "filmgrain_avx2",
        "ipred_avx2",
        "loopfilter_avx2",
        "looprestoration_avx2",
        "mc_avx2",
        "filmgrain_sse",
        "ipred_sse",
        "loopfilter_sse",
        "looprestoration_sse",
        "mc_sse",
        "cdef16_avx512",
        "filmgrain16_avx512",
        "ipred16_avx512",
        "itx16_avx512",
        "loopfilter16_avx512",
        "looprestoration16_avx512",
        "mc16_avx512",
        "cdef16_avx2",
        "filmgrain16_avx2",
        "ipred16_avx2",
        "itx16_avx2",
        "loopfilter16_avx2",
        "looprestoration16_avx2",
        "mc16_avx2",
        "cdef16_sse",
        "filmgrain16_sse",
        "ipred16_sse",
        "itx16_sse",
        "loopfilter16_sse",
        "looprestoration16_sse",
        "mc16_sse",
    ];
    std::fs::create_dir_all(out.join("asm")).unwrap();
    let run = |cmd: &mut Command, what: &str| {
        let o = cmd.output().unwrap_or_else(|e| panic!("dav1d {what}: {e} (RETINA_NO_DAV1D=1 builds without dav1d)"));
        if !o.status.success() {
            panic!(
                "dav1d {what} failed (RETINA_NO_DAV1D=1 builds without dav1d):\n{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
        }
        o
    };
    let asm_objs: Vec<std::path::PathBuf> = std::thread::scope(|sc| {
        let hs: Vec<_> = asm
            .iter()
            .map(|a| {
                let (s, out) = (&s, &out);
                let run = &run;
                let nasm = &nasm;
                sc.spawn(move || {
                    let o = out.join("asm").join(format!("{a}.o"));
                    let mut inc_s = s.as_os_str().to_owned();
                    inc_s.push("/");
                    let mut inc_o = out.as_os_str().to_owned();
                    inc_o.push("/");
                    run(
                        Command::new(nasm).args(["-f", "elf64", "-I"]).arg(inc_s).arg("-I").arg(inc_o).arg(s.join(format!("x86/{a}.asm"))).arg("-o").arg(&o),
                        "nasm",
                    );
                    o
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    objs.extend(asm_objs);
    // Rename every global symbol dav1d defines (C and assembly, and the references to them).
    let mut names = std::collections::BTreeSet::new();
    for o in &objs {
        let r = run(Command::new("nm").args(["--defined-only", "-g", "-P"]).arg(o), "nm");
        for l in String::from_utf8_lossy(&r.stdout).lines() {
            if let Some(n) = l.split_whitespace().next().filter(|n| n.starts_with("dav1d_")) {
                names.insert(n.to_string());
            }
        }
    }
    let map = out.join("rename.map");
    std::fs::write(&map, names.iter().map(|n| format!("{n} rt_{n}\n")).collect::<String>()).unwrap();
    // Retina's C interface to it (MIT), compiled against dav1d's headers and renamed too.
    let mut b = cc::Build::new();
    b.include(src.join("include")).out_dir(out.join("shim")).file("third_party/rt_dav1d.c").opt_level(2).cargo_metadata(false);
    objs.extend(b.compile_intermediates());
    let renamed: Vec<std::path::PathBuf> = objs
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let r = out.join(format!("r{i}.o"));
            run(Command::new("objcopy").arg(format!("--redefine-syms={}", map.display())).arg(o).arg(&r), "objcopy");
            r
        })
        .collect();
    let lib = out.join("libretina_dav1d.a");
    let _ = std::fs::remove_file(&lib);
    run(Command::new("ar").arg("crs").arg(&lib).args(&renamed), "ar");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=retina_dav1d");
    println!("cargo:rustc-cfg=retina_dav1d");
}

fn main() {
    build_dav1d();
    build_libvpx();
    build_aacenc();
    build_ittiam();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Windows gives the main thread 1 MiB of stack; give it Linux's 8 MiB so the decoders
        // that run on it behave the same everywhere.
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-env-changed=CXXSTDLIB");
    if std::env::var("CXXSTDLIB").map(|v| !v.is_empty()).unwrap_or(true) {
        // The OpenH264 build links a C++ runtime itself.
        return;
    }
    // An empty CXXSTDLIB stops the OpenH264 build from naming a C++ runtime, so name one here.
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if env == "msvc" {
        // MSVC links its C++ runtime through the compiler's default libraries.
        return;
    }
    if os == "macos" || os == "ios" {
        // libc++ is part of the operating system; there is no libstdc++ to link.
        println!("cargo:rustc-link-lib=dylib=c++");
        return;
    }
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".into());
    let found = Command::new(&cxx)
        .arg("-print-file-name=libstdc++.a")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.exists());
    match found.as_ref().and_then(|p| p.parent()) {
        Some(dir) => {
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=static=stdc++");
        }
        None => println!("cargo:rustc-link-lib=dylib=stdc++"),
    }
}
