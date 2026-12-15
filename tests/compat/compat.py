#!/usr/bin/env python3
"""FFmpeg-as-oracle conformance harness for Retina's FFmpeg-compatible CLI.

Every corpus row is an FFmpeg or ffprobe command line as agents write it. The harness runs it
with `ffmpeg`/`ffprobe` (the oracle) and with `retina`/`retina probe`, each run in its own empty
directory, then compares what they produced:

- output files: video and images are decoded by FFmpeg to raw frames and compared frame by
  frame (PSNR of each YUV plane, tolerance per row), audio as float samples (max error);
- stdout: probe output (JSON, CSV, default, flat) field by field, numbers with a tolerance;
- detector log lines on stderr (`[scdet @ 0x...] lavfi.scd.score: ...`), parsed by value,
  times with a tolerance;
- wall time (Retina/FFmpeg ratio) and a token proxy (bytes an agent reads / 4 plus image
  tokens at width x height / 750).

No hand labels, no LLM. A mismatch names the first differing frame, sample, field or line.
A command that takes under two seconds runs twice with each tool. Every run keeps its own
directory, log and exit code, and every Retina run is compared with every FFmpeg run; only the
wall time is the faster of the two.

When a comparison fails, both tools run again (four FFmpeg and at least two Retina runs in all).
The row is ORACLE_UNSTABLE, which does not fail, only if FFmpeg's own runs differ beyond the
row's tolerance, Retina's runs agree, and one FFmpeg run matches all of Retina's. A Retina result
that no FFmpeg run gave is a MISMATCH. The tolerance is never changed, and the outputs are kept.

Every command (both tools, the set-up of a row and the decoding of the results) runs under a
memory limit and a time limit (`--max-memory`, `--timeout`; scripts/guard.py). One that reaches a
limit is never a pass, a difference or an expected failure: the row is an error. A row whose
command has a generated source without an end (`-f lavfi -i color=red`) stops the run before it
starts: give the source a duration (`d=`), or say in `endless_source` why the row needs it.

Two results are reported separately:
- output: fails on MISMATCH, ERROR, UNSUPPORTED, ORACLE_FAIL (FFmpeg itself failed, so nothing
  was compared) and HARNESS_ERROR (a comparison that compared nothing is one);
A row may also say how Retina refuses it (`refuses`): FFmpeg runs it, and Retina must stop with
exit 69, say that text and write no file. Such a row is REFUSED: documented, not a match.
- timing: every compared row slower than its limit (SLOW) or than the baseline (REGRESSED).
Exit status: 0 the output passes (slow rows are listed); 1 the output fails; 2 the run could not
start (no tool, a missing clip, no case selected); 3 with `--timing-gate` only: the output
passes and the timing does not.
Usage: see `scripts/compat.sh` or `python3 tests/compat/compat.py --help`.
"""
import sys
if sys.version_info < (3, 11):
    sys.exit("compat: cannot run: Python 3.11 or later is needed (this is " + sys.version.split()[0] + ")")
import argparse, filecmp, hashlib, importlib.util, json, math, os, random, re, shlex, shutil, time, tomllib
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(REPO, "scripts"))
import guard, oracle
CACHE = os.environ.get("RETINA_COMPAT_CACHE", os.path.expanduser("~/.cache/retina-compat"))
# Isolate concurrent runs that share the same clip cache.
WORK = os.path.join(CACHE, "work", f"run-{os.getpid()}")
CORPUS_DIR = os.environ.get("RETINA_CORPUS", os.path.expanduser("~/Videos/retina-real-corpus"))
DEV_CLIPS = ["food24", "Xx-5LK-nin8", "surf-2015", "traffic42", "4k-coast13", "o95i0rBLUsI", "drone1", "train12",
             "flamingos", "iceland", "skiing18", "surf25", "wU0SakpKJDk", "wildlife2", "wildlife21"]
# Exit code Retina uses for a command shape it does not support (EX_UNAVAILABLE).
UNSUPPORTED_RC = 69
# Every exit code Retina has (docs/REFERENCE.md). Another one is a crash (101: a panic).
RETINA_RC = {0, 1, 2, 3, UNSUPPORTED_RC}
# Python packages the comparisons need: module -> (package, what for).
PACKAGES = {"numpy": ("numpy", "PSNR and sound envelopes"), "PIL": ("Pillow", "animated WebP, which FFmpeg does not decode")}
FAMILIES = {  # table row -> family (see docs/bench/compat-fast.md)
    1: "A", 2: "A", 3: "A", 14: "A",
    4: "B", 5: "B", 12: "B",
    6: "C", 9: "C", 13: "C",
    7: "D", 8: "D", 10: "D", 11: "D",
}
ROW_NAMES = {1: "understand", 2: "find events", 3: "LLM context", 4: "audio for STT", 5: "measure audio", 6: "edit",
             7: "aspect", 8: "overlay", 9: "encode a render", 10: "compose", 11: "transitions/pace",
             12: "normalise/mix audio", 13: "export", 14: "QA a render"}


MEMORY = None  # bytes for all the commands that run at once (None: scripts/guard.py's default)


class Stopped(RuntimeError):
    """A command of the harness did not end by itself: what it printed is not a result."""


def tool(cmd):
    """Run one of the harness's own commands (bytes)."""
    r = guard.run(cmd, memory=MEMORY)
    if r.limit or r.returncode < 0:
        raise Stopped(f"{' '.join(cmd)[:160]}: stopped at {r.limit or f'signal {-r.returncode}'}")
    return r


def sh(cmd):
    r = tool(cmd)
    r.stdout, r.stderr = r.stdout.decode("utf-8", "replace"), r.stderr.decode("utf-8", "replace")
    return r


# ---------------------------------------------------------------- clips

def keyframes(path):
    r = sh(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0", path])
    return sorted(float(l.split(",")[0]) for l in r.stdout.split() if ",K" in l and l.split(",")[0] not in ("", "N/A"))


# Clips made from the excerpts: name -> (source clip, extension, FFmpeg options).
DERIVED = {
    # H.264 High with B-frames + AAC, 1080p: the most common agent input.
    "h264_1080": ("food24", "mp4", ["-vf", "scale=1920:-2", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-c:a", "aac", "-b:a", "128k"]),
    # HEVC Main + AAC.
    "hevc_1080": ("flamingos", "mp4", ["-vf", "scale=1920:-2", "-c:v", "libx265", "-preset", "ultrafast", "-crf", "24", "-c:a", "aac", "-tag:v", "hvc1"]),
    # A phone clip: portrait by rotation metadata.
    "phone_rot90": ("wildlife2", "mp4", ["-vf", "scale=1280:-2", "-c:v", "libx264", "-preset", "veryfast", "-crf", "22", "-an"]),
    # Speech-like audio only, WAV.
    "audio_wav": ("food24", "wav", ["-vn", "-c:a", "pcm_s16le", "-ar", "48000"]),
    # The AAC clip's sound decoded by FFmpeg to 32-bit float WAV: both arms read the same
    # samples, so float filters compare exactly.
    "audio_f32": ("h264_1080", "wav", ["-vn", "-c:a", "pcm_f32le"]),
    # A picture that holds still for 1.5 s, then moves again (freezedetect).
    "freeze_h264": ("iceland", "mp4", ["-vf", "scale=1280:-2,trim=end=2,setpts=PTS-STARTPTS,tpad=stop_mode=clone:stop_duration=1.5", "-an", "-c:v", "libx264", "-preset", "veryfast", "-crf", "18"]),
}
# Every clip name, present or not: which clip a row gets must not depend on what is on disk.
CLIP_NAMES = [*DEV_CLIPS, "coast_black_tail", *DERIVED]


def prepare_clips(wanted):
    """Cut short excerpts of the dev clips once (stream copy from a key frame, so the bitstream
    is the real one) and derive a few other formats, as far as `wanted` (names) needs them.
    Returns ({name: path}, {name: why it is missing})."""
    d = os.path.join(CACHE, "clips")
    os.makedirs(d, exist_ok=True)
    out, missing = {}, {}
    need = set(wanted)
    for name in reversed(DERIVED):  # a derived clip's source comes before it
        if name in need:
            need.add(DERIVED[name][0])
    for c in DEV_CLIPS:
        src = os.path.join(CORPUS_DIR, c + ".webm")
        if c not in need and c + "_full" not in need:
            continue
        if not os.path.exists(src):
            for n in (c, c + "_full"):
                if n in need:
                    missing[n] = f"{src} does not exist (docs/FOOTAGE.md, selection=dev)"
            continue
        if c + "_full" in need:
            out[c + "_full"] = src
        if c not in need:
            continue
        dst = os.path.join(d, c + "_6s.webm")
        if not os.path.exists(dst):
            ks = keyframes(src)
            dur = float(sh(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", src]).stdout.strip() or 0)
            k = min((k for k in ks if k >= dur * 0.25), default=ks[0] if ks else 0.0)
            tmp = dst + ".tmp.webm"
            # Both streams copied from the key frame (the real bitstream), then the audio
            # re-encoded to Opus on its own: a stream-copied Opus cut holds a damaged packet.
            cut = dst + ".cut.webm"
            r = sh(["ffmpeg", "-v", "error", "-y", "-ss", f"{k:.6f}", "-i", src, "-t", "6", "-map", "0", "-c", "copy", cut])
            if r.returncode == 0:
                r = sh(["ffmpeg", "-v", "quiet", "-y", "-i", cut, "-map", "0", "-c:v", "copy", "-c:a", "libopus", "-b:a", "160k", tmp])
            if os.path.exists(cut):
                os.remove(cut)
            if r.returncode:
                missing[c] = "FFmpeg could not cut it: " + r.stderr[-300:].strip()
                continue
            os.replace(tmp, dst)
        out[c] = dst
    if "coast_black_tail" in need:
        tail = os.path.join(d, "coast_black_tail.webm")
        src = os.path.join(CORPUS_DIR, "4k-coast13.webm")
        if not os.path.exists(src):
            missing["coast_black_tail"] = f"{src} does not exist (docs/FOOTAGE.md, selection=dev)"
        else:
            if not os.path.exists(tail):
                ks = keyframes(src)
                k = max((x for x in ks if x <= 97.5), default=0.0)
                tmp = tail + ".tmp.webm"
                r = sh(["ffmpeg", "-v", "error", "-y", "-ss", f"{k:.6f}", "-i", src, "-map", "0", "-c", "copy", tmp])
                if r.returncode == 0:
                    os.replace(tmp, tail)
                else:
                    missing["coast_black_tail"] = "FFmpeg could not cut it: " + r.stderr[-300:].strip()
            if os.path.exists(tail):
                out["coast_black_tail"] = tail
    for name, (base, ext, args) in DERIVED.items():
        dst = os.path.join(d, f"{name}.{ext}")
        if name not in need:
            continue
        if base not in out:
            missing[name] = f"it is made from {base}, which is missing"
            continue
        if not os.path.exists(dst):
            tmp = dst + ".tmp." + ext
            r = sh(["ffmpeg", "-v", "error", "-y", "-i", out[base], *args, tmp])
            if r.returncode == 0 and name == "phone_rot90":
                rot = dst + ".rot.mp4"
                r = sh(["ffmpeg", "-v", "error", "-y", "-display_rotation", "90", "-i", tmp, "-c", "copy", rot])
                if r.returncode == 0:
                    os.replace(rot, tmp)
            if r.returncode:
                missing[name] = "FFmpeg could not make it: " + r.stderr[-300:].strip()
                continue
            os.replace(tmp, dst)
        out[name] = dst
    return out, missing


# ---------------------------------------------------------------- running

def retina_argv(argv, retina):
    if argv[0] == "ffprobe":
        return [retina, "probe", *argv[1:]]
    if argv[0] == "ffmpeg":
        return [retina, *argv[1:]]
    raise ValueError("a command starts with ffmpeg or ffprobe: " + " ".join(argv))


def run_arm(argv, cwd, cpus):
    pre = ["taskset", "-c", cpus] if cpus and shutil.which("taskset") else []
    r = guard.run(pre + argv, cwd=cwd, memory=MEMORY)
    return dict(limit=r.limit, rc=r.returncode, stdout=r.stdout.decode("utf-8", "replace"), stderr=r.stderr.decode("utf-8", "replace"), wall=r.wall, peak=r.peak)


def died(arm, r):
    """How a run ended when it did not end by itself: a limit, a signal or a panic; else None.
    Never an expected failure, whatever the other tool did."""
    if r.get("limit"):
        return r["limit"]
    if r["rc"] < 0:
        return f"signal {-r['rc']}"
    # A signal seen through a wrapper (timeout, a shell): 128 + its number. FFmpeg's own codes
    # are 256 - errno, from 120 up, so only those of the fatal signals count for it.
    if r["rc"] in (124, 128 + 4, 128 + 6, 128 + 7, 128 + 8, 128 + 9, 128 + 11, 128 + 15):
        return f"exit {r['rc']}: a timeout or a fatal signal"
    if arm == "retina" and (r["rc"] not in RETINA_RC or "panicked at" in r["stderr"]):
        return f"exit {r['rc']}: a panic or a crash"
    return None


# ---------------------------------------------------------------- comparing

VIDEO_EXT = {"mp4", "mov", "m4v", "mkv", "webm", "gif", "avi", "ts", "webp", "apng", "nut"}
IMAGE_EXT = {"png", "jpg", "jpeg", "bmp", "ppm", "pgm", "tif", "tiff"}
AUDIO_EXT = {"wav", "flac", "mp3", "m4a", "opus", "ogg", "aac", "mka", "pcm", "s16le", "f32le"}
TEXT_EXT = {"txt", "csv", "json", "log", "md5", "srt", "vtt"}


def start_times(path):
    """The format's and each stream's start_time (s), as ffprobe reads the file."""
    r = sh(["ffprobe", "-v", "error", "-show_entries", "stream=codec_type,start_time", "-show_entries", "format=start_time", "-of", "json", path])
    try:
        j = json.loads(r.stdout)
    except Exception:
        return None
    f = lambda v: float(v) if v not in (None, "N/A") else None
    return [("format", f(j.get("format", {}).get("start_time")))] + [(x.get("codec_type"), f(x.get("start_time"))) for x in j.get("streams", [])]


def probe_json(path):
    r = sh(["ffprobe", "-v", "error", "-show_entries", "stream=index,codec_type,codec_name,width,height,nb_read_frames,sample_rate,channels,pix_fmt",
            "-show_entries", "format=duration,format_name", "-count_frames", "-of", "json", path])
    try:
        return json.loads(r.stdout)
    except Exception:
        return {}


def webp_frames(path, w, h):
    """Animated WebP, which FFmpeg cannot decode: every frame as planar 4:4:4 YUV at w x h (Pillow)."""
    from PIL import Image, ImageSequence
    out = []
    with Image.open(path) as im:
        for fr in ImageSequence.Iterator(im):
            out.append(b"".join(p.resize((w, h), Image.NEAREST).tobytes() for p in fr.convert("RGB").convert("YCbCr").split()))
    return out


def webp_size(path):
    from PIL import Image
    with Image.open(path) as im:
        return im.size


def frames_of(path, w, h):
    """Every video frame of `path` as planar 8-bit 4:4:4 YUV at w x h, in full range whatever the
    file's own range is (FFmpeg decodes both arms' files)."""
    if path.lower().endswith(".webp"):
        return webp_frames(path, w, h)
    # passthrough: every decoded frame once (no frame rate conversion that would duplicate
    # or drop frames around timestamp gaps).
    r = tool(["ffmpeg", "-v", "error", "-i", path, "-map", "0:v:0", "-vf", f"scale={w}:{h}:flags=neighbor:out_range=pc", "-pix_fmt", "yuv444p", "-fps_mode", "passthrough", "-f", "rawvideo", "-"])
    n = w * h * 3
    return [r.stdout[i:i + n] for i in range(0, len(r.stdout) - n + 1, n)]


def psnr(a, b):
    if a == b:
        return math.inf
    s = 0
    for x, y in zip(a, b):
        s += (x - y) * (x - y)
    mse = s / max(1, len(a))
    return math.inf if mse == 0 else 10 * math.log10(255 * 255 / mse)


def psnr_fast(a, b):
    try:
        import numpy as np
        x = np.frombuffer(a, np.uint8).astype(np.int32)
        y = np.frombuffer(b, np.uint8).astype(np.int32)
        mse = float(((x - y) ** 2).mean())
        return math.inf if mse == 0 else 10 * math.log10(255 * 255 / mse)
    except ImportError:
        return psnr(a, b)


def compare_visual(fa, fr, tol):
    """FFmpeg's file `fa` against Retina's `fr`: stream facts, then every frame."""
    pa, pr = probe_json(fa), probe_json(fr)
    va = next((s for s in pa.get("streams", []) if s.get("codec_type") == "video"), None)
    vr = next((s for s in pr.get("streams", []) if s.get("codec_type") == "video"), None)
    if fa.lower().endswith(".webp"):
        (wa, ha), (wr, hr) = webp_size(fa), webp_size(fr)
        va, vr = dict(width=wa, height=ha), dict(width=wr, height=hr)
    if va is None or vr is None:
        return (va is None) == (vr is None), "no video stream" + ("" if (va is None) == (vr is None) else " in one arm")
    if (va.get("width"), va.get("height")) != (vr.get("width"), vr.get("height")):
        return False, f"size {va.get('width')}x{va.get('height')} vs {vr.get('width')}x{vr.get('height')}"
    w, h = int(va["width"]), int(va["height"])
    # Compare at most 640 px wide (neighbour sampling keeps pixels, only fewer of them).
    k = max(1, math.ceil(w / 640))
    cw, ch = max(2, w // k), max(2, h // k)
    A, R = frames_of(fa, cw, ch), frames_of(fr, cw, ch)
    nt = tol.get("frames", 0)
    if "frames_rel" in tol:
        # Outputs cut by size (-fs): the encoders spend different bits per frame.
        nt = max(nt, int(tol["frames_rel"] * max(len(A), len(R))))
    # The pictures both files have are compared whatever the counts: a wrong count never hides
    # wrong pictures.
    count_ok = abs(len(A) - len(R)) <= nt and bool(A) == bool(R)
    n = cw * ch
    worst, at = [math.inf] * 3, [-1] * 3
    for i, (a, b) in enumerate(zip(A, R)):
        for p in range(3):
            v = psnr_fast(a[p * n:(p + 1) * n], b[p * n:(p + 1) * n])
            if v < worst[p]:
                worst[p], at[p] = v, i
    # The floor is for luma; the colour planes keep to the same one (`psnr_chroma` where a row
    # needs its own), so a wrong matrix or swapped planes cannot pass on luma alone.
    need = [tol.get("psnr", 40)] + [tol.get("psnr_chroma", tol.get("psnr", 40))] * 2
    bad = [p for p in range(3) if worst[p] < need[p]]
    shared = min(len(A), len(R))
    det = (f"{len(A)} frames" if len(A) == len(R) else f"frames {len(A)} vs {len(R)}, the first {shared} compared") + f", min PSNR {worst[0]:.1f} dB, chroma {min(worst[1:]):.1f} dB"
    if bad:
        p = bad[0]
        det += f": {'YUV'[p]} {worst[p]:.5f} dB at frame {at[p]} (need {need[p]})"
    return count_ok and not bad, det


def pcm_of(path):
    # Silence up to the first timestamp: a late audio start is kept as a time offset by FFmpeg
    # and may be written as leading silence by retina; both play the same.
    r = tool(["ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-af", "aresample=async=1:first_pts=0", "-f", "f32le", "-"])
    import array
    a = array.array("f")
    a.frombytes(r.stdout[: len(r.stdout) // 4 * 4])
    ch = 1
    p = probe_json(path)
    for s in p.get("streams", []):
        if s.get("codec_type") == "audio":
            ch = int(s.get("channels") or 1)
            sr = int(s.get("sample_rate") or 0)
            return a, ch, sr
    return a, ch, 0


def compare_audio(fa, fr, tol):
    A, ca, ra = pcm_of(fa)
    R, cr, rr = pcm_of(fr)
    if (ca, ra) != (cr, rr):
        return False, f"layout {ca}ch {ra} Hz vs {cr}ch {rr} Hz"
    na, nr = len(A) // max(ca, 1), len(R) // max(cr, 1)
    if abs(na - nr) > tol.get("samples", 2048):
        return False, f"samples {na} vs {nr}"
    # Timestamps in milliseconds (Matroska) shift FFmpeg's start by up to half a millisecond:
    # line the two up within +-64 samples on a window in the middle first.
    c = max(ca, 1)
    lag = 0
    mid, w = (min(na, nr) // 2), 2400
    if min(na, nr) > 2 * w + 256:
        xa = [A[(mid + i) * c] for i in range(w)]
        best, e0 = None, None
        for l in range(-64, 65):
            xr = [R[(mid + i + l) * c] for i in range(w)]
            e = sum((x - y) * (x - y) for x, y in zip(xa, xr))
            if l == 0:
                e0 = e
            if best is None or e < best[0]:
                best = (e, l)
        # Shift only when it clearly lines the two up (not on noise or silence).
        lag = best[1] if best[0] < 0.25 * e0 else 0
    if lag > 0:
        R = R[lag * c:]
    elif lag < 0:
        A = A[-lag * c:]
    n = min(len(A), len(R))
    if "env_db" in tol:
        # Time-stretch on lossy sources: decoders that differ by 1e-6 can move a WSOLA splice,
        # so compare the 50 ms RMS envelope (dB, where either is above -50 dBFS).
        import numpy as np
        a_ = np.asarray(A[:n], dtype=np.float64).reshape(-1, max(ca, 1))
        r_ = np.asarray(R[:n], dtype=np.float64).reshape(-1, max(ca, 1))
        w = max(1, ra // 20)
        m = len(a_) // w
        ea = 10 * np.log10(np.maximum((a_[:m * w] ** 2).reshape(m, -1).mean(1), 1e-12))
        er = 10 * np.log10(np.maximum((r_[:m * w] ** 2).reshape(m, -1).mean(1), 1e-12))
        loud = (ea > -50) | (er > -50)
        worst = float(np.abs(ea - er)[loud].max()) if loud.any() else 0.0
        ok = worst <= tol["env_db"]
        return ok, f"{na} samples/ch, envelope within {worst:.2f} dB" + ("" if ok else f" (allowed {tol['env_db']})")
    if "snr" in tol:
        # Lossy outputs: signal-to-noise ratio of Retina's decode against FFmpeg's.
        try:
            import numpy as np
            a_, r_ = np.asarray(A[:n], dtype=np.float64), np.asarray(R[:n], dtype=np.float64)
            sig, err = float((a_ * a_).sum()), float(((a_ - r_) ** 2).sum())
        except ImportError:
            sig = sum(x * x for x in A[:n])
            err = sum((x - y) ** 2 for x, y in zip(A[:n], R[:n]))
        snr = math.inf if err == 0 else 10 * math.log10(max(sig, 1e-30) / err)
        ok = snr >= tol["snr"]
        return ok, f"{na} samples/ch, SNR {snr:.1f} dB" + ("" if ok else f" (need {tol['snr']})")
    try:
        import numpy as np
        d_ = np.abs(np.asarray(A[:n], dtype=np.float64) - np.asarray(R[:n], dtype=np.float64))
        at = int(d_.argmax()) if n else -1
        worst = float(d_[at]) if n else 0.0
    except ImportError:
        worst, at = 0.0, -1
        for i in range(n):
            d = abs(A[i] - R[i])
            if d > worst:
                worst, at = d, i
    need = tol.get("max_err", 1e-3)
    ok = worst <= need
    shift = f" (shifted {lag} samples)" if lag else ""
    return ok, f"{na} samples/ch, max error {worst:.2e}{shift}" + ("" if ok else f" at sample {at // max(ca, 1)} (allowed {need})")


NUM = re.compile(r"^-?((\d+(\.\d*)?|\.\d+)(e-?\d+)?|inf)$")


def close(a, b, tol, key=""):
    if a == b:
        return True
    sa, sb = str(a).strip(), str(b).strip()
    if NUM.match(sa) and NUM.match(sb):
        x, y = float(sa), float(sb)
        # Levels under the floor are digital silence in both (decoders differ in their noise).
        if "floor" in tol and x <= tol["floor"] and y <= tol["floor"]:
            return True
        t = tol.get("time", 0.002) if ("time" in key or key.endswith("_s") or "duration" in key or "start" in key or "end" in key) else 0.0
        return abs(x - y) <= max(t, tol.get("rel", 1e-6) * max(abs(x), abs(y)), tol.get("abs", 0.0), 1e-9)
    # Rationals (30000/1001).
    if "/" in sa and "/" in sb:
        try:
            p, q = (float(v) for v in sa.split("/"))
            r_, s_ = (float(v) for v in sb.split("/"))
            # The same rate written two ways (60000/1001 vs FFmpeg's 19001/317 from ms stamps).
            return bool(q and s_ and abs(p / q - r_ / s_) <= 1e-5 * max(abs(p / q), 1e-9))
        except ValueError:
            return False
    return False


def flatten(o, prefix=""):
    if isinstance(o, dict):
        for k, v in o.items():
            yield from flatten(v, f"{prefix}.{k}" if prefix else k)
    elif isinstance(o, list):
        for i, v in enumerate(o):
            yield from flatten(v, f"{prefix}[{i}]")
    else:
        yield prefix, o


def series(lines):
    """The level over time that `ametadata=print` wrote: the power (mean square) in every half
    second, and where the timed frames start and end."""
    at, frames = None, []
    for l in lines:
        m = re.match(r"frame:\d+ +pts:\S+ +pts_time:(\S+)", l)
        if m:
            at = None if m[1] == "NOPTS" else float(m[1])
        elif "=" in l and at is not None:
            v = l.split("=", 1)[1]
            frames.append((at, 0.0 if v in ("-inf", "nan") else 10 ** (float(v) / 10)))
    if len(frames) < 2:
        return {}, None, None
    ends = [t for t, _ in frames[1:]] + [2 * frames[-1][0] - frames[-2][0]]
    power, length = {}, {}
    for (t, p), e in zip(frames, ends):
        # A frame longer than a window counts in each it covers.
        while e - t > 1e-9:
            w = int(t / 0.5 + 1e-9)
            d = min(e, (w + 1) * 0.5) - t
            power[w], length[w] = power.get(w, 0) + p * d, length.get(w, 0) + d
            t += d
    return {w: power[w] / length[w] for w in power if length[w] > 0.25}, frames[0][0], ends[-1]


def compare_series(la, lr, tol):
    """Levels measured over frames of different lengths: the same sound has the same level in every
    half second (`series_db`), and starts and ends at the same time (`series_time`)."""
    (pa, sa, ea), (pr, sr, er) = series(la), series(lr)
    both = sorted(set(pa) & set(pr))
    if not both:
        return False, f"{len(la)} lines vs {len(lr)}: no level over a shared time"
    db = lambda p: 10 * math.log10(max(p, 1e-9))
    worst = max(abs(db(pa[w]) - db(pr[w])) for w in both)
    dt = max(abs(sa - sr), abs(ea - er))
    det = f"{len(la)} lines vs {len(lr)}: level within {worst:.2f} dB in {len(both)} half seconds, start and end within {dt:.3f} s"
    return worst <= tol["series_db"] and dt <= tol.get("series_time", 0.05), det


def compare_stdout(a, r, tol):
    a_s, r_s = a.strip(), r.strip()
    if a_s == r_s:
        return True, "identical"
    try:
        ja, jr = json.loads(a_s), json.loads(r_s)
        fa, fr = dict(flatten(ja)), dict(flatten(jr))
        ignore = set(tol.get("ignore", []))
        for k in fa:
            if any(re.search(p, k) for p in ignore):
                continue
            if k not in fr:
                return False, f"missing field {k} (= {fa[k]!r})"
            if not close(fa[k], fr[k], tol, k):
                return False, f"field {k}: {fa[k]!r} vs {fr[k]!r}"
        extra = [k for k in fr if k not in fa and not any(re.search(p, k) for p in ignore)]
        if extra:
            return False, f"extra field {extra[0]}"
        return True, f"{len(fa)} fields match"
    except (json.JSONDecodeError, ValueError):
        pass
    skip = tol.get("ignore_lines")
    la = [l for l in a_s.splitlines() if not (skip and re.search(skip, l))]
    lr = [l for l in r_s.splitlines() if not (skip and re.search(skip, l))]
    if "series_db" in tol:
        return compare_series(la, lr, tol)
    if len(la) != len(lr):
        return False, f"{len(la)} lines vs {len(lr)}; first: {la[:1]} vs {lr[:1]}"
    for i, (x, y) in enumerate(zip(la, lr)):
        tx, ty = re.split(r"([,=|:\s]+)", x), re.split(r"([,=|:\s]+)", y)
        if len(tx) != len(ty) or not all(close(p, q, tol, "time" if tol.get("csv_time") else x) for p, q in zip(tx, ty)):
            return False, f"line {i + 1}: {x!r} vs {y!r}"
    return True, f"{len(la)} lines match"


LOG_LINE = re.compile(r"^\[(\w+) @ (0x)?[0-9a-fA-F]+\]\s*(.*)$")
KV = re.compile(r"([A-Za-z_][\w.]*)\s*:\s*(\S+)")


def log_records(stderr, name):
    recs = []
    for line in stderr.replace("\r", "\n").splitlines():
        m = LOG_LINE.match(line.strip())
        if not m or m.group(1) != name:
            continue
        body = m.group(3)
        kv = [(k, v.rstrip(",")) for k, v in KV.findall(body)]
        if kv:
            recs.append(kv)
    return recs


def compare_log(a, r, name, tol):
    # FFmpeg 8 configures a throwaway copy of some graphs first; its volumedetect then reports
    # an empty `n_samples: 0` before the real summary.
    # SEI side data (showinfo's "side data - ... SEI message: UUID=..." lines): FFmpeg repeats
    # SEI held in the HEVC extradata on the first frame of each decoder thread, so its count
    # depends on -threads (308, 39 or 20 lines for one clip). Retina prints in-band SEI only.
    drop = lambda recs: [x for x in recs if x != [("n_samples", "0")] and x[0][0] != "message"]
    A, R = drop(log_records(a, name)), drop(log_records(r, name))
    ignore = set(tol.get("ignore_keys", []))
    ignore_re = tol.get("ignore_keys_re")
    if ignore_re:
        A = [[kv for kv in x if not re.match(ignore_re, kv[0])] for x in A]
        R = [[kv for kv in x if not re.match(ignore_re, kv[0])] for x in R]
        A, R = [x for x in A if x], [x for x in R if x]
    def same(x, y):
        x = [kv for kv in x if kv[0] not in ignore]
        y = [kv for kv in y if kv[0] not in ignore]
        return [k for k, _ in x] == [k for k, _ in y] and all(close(v, w, tol, k) for (k, v), (_, w) in zip(x, y))
    if len(A) == len(R) + 1 and R:
        # FFmpeg builds some log lines from several av_log calls (ebur128's peaks); another
        # thread logging in between (the decoder) splits one line in two. Accept exactly one
        # such split in the oracle's output when joining it back makes everything match.
        for j in range(len(A) - 1):
            B = A[:j] + [A[j] + A[j + 1]] + A[j + 2:]
            if all(same(x, y) for x, y in zip(B, R)):
                return True, f"{name}: {len(R)} lines match (FFmpeg's line {j + 1} was split by another thread's log)"
    if len(A) != len(R):
        return False, f"{name}: {len(A)} lines vs {len(R)}; first ffmpeg {A[:1]} retina {R[:1]}"
    for i, (x, y) in enumerate(zip(A, R)):
        x = [kv for kv in x if kv[0] not in ignore]
        y = [kv for kv in y if kv[0] not in ignore]
        if [k for k, _ in x] != [k for k, _ in y]:
            return False, f"{name} line {i + 1}: keys {[k for k, _ in x]} vs {[k for k, _ in y]}"
        for (k, v), (_, w) in zip(x, y):
            if not close(v, w, tol, k):
                return False, f"{name} line {i + 1}: {k} {v} vs {w}"
    return True, f"{name}: {len(A)} lines match"


def image_tokens(path):
    p = probe_json(path)
    for s in p.get("streams", []):
        if s.get("codec_type") == "video" and s.get("width"):
            return int(s["width"]) * int(s["height"]) / 750
    return 0


def outputs_in(d, skip):
    out = []
    for root, _, files in os.walk(d):
        for f in files:
            p = os.path.join(root, f)
            if os.path.relpath(p, d) in skip or os.path.islink(p):
                continue
            out.append(os.path.relpath(p, d))
    return sorted(out)


def waived(matches, oracle_agrees, retina_agrees):
    """Whether a failed comparison is the oracle's own doing: FFmpeg's runs differ beyond the
    tolerance, Retina's agree, and at least one FFmpeg run matches every Retina run.
    `matches[i][j]`: FFmpeg run i against Retina run j."""
    return not oracle_agrees and retina_agrees and any(row and all(row) for row in matches)


def last_json(t):
    """The last JSON object a filter prints on stderr (loudnorm print_format=json)."""
    end = t.rfind("}")
    start = t.rfind("{", 0, end + 1)
    return t[start:end + 1] if start >= 0 and end > start else ""


def read(path, mode="r"):
    with open(path, mode, errors=None if "b" in mode else "replace") as f:
        return f.read()


def same_bytes(a, b, checks):
    """Two runs of one tool gave the same files, stdout and (where a check reads it) log."""
    if a["rc"] != b["rc"] or a["stdout"] != b["stdout"] or a["outputs"] != b["outputs"]:
        return False
    if any(c.startswith("log:") or c in ("json:stderr", "banner") for c in checks):
        clean = lambda t: re.sub(r"@ (0x)?[0-9a-fA-F]+\]", "@]", t)
        if clean(a["stderr"]) != clean(b["stderr"]):
            return False
    return all(filecmp.cmp(os.path.join(a["dir"], f), os.path.join(b["dir"], f), shallow=False) for f in a["outputs"])


CHECKS = ("files", "stdout", "codecs", "raw", "json:stderr", "banner", "exit")


def known_check(c):
    """A check by name, or one with an argument: `log:<filter>`, `probe:<ffprobe -show_entries>`."""
    return c in CHECKS or c.startswith(("log:", "probe:"))


def banner(stderr):
    """What FFmpeg's summary of the inputs says (`Input #0, ...`): {what: value}."""
    out, n = {}, None
    for l in stderr.splitlines():
        if m := re.match(r"Input #(\d+), ([^ ]+), from", l):
            n = m.group(1)
            out[f"input {n}"] = m.group(2)
        elif l.startswith(("Output #", "Stream mapping:")):
            n = None
        elif n is not None and (m := re.match(r"\s+Duration: ([^,]+)(?:, start: ([^,]+))?", l)):
            h = [float(x) for x in m.group(1).split(":")] if ":" in m.group(1) else None
            out[f"duration {n}"] = h[0] * 3600 + h[1] * 60 + h[2] if h else m.group(1)
            out[f"start {n}"] = m.group(2)
        elif n is not None and (m := re.match(r"\s+Stream #(\d+:\d+)(?:\[0x[0-9a-f]+\])?(?:\((\w+)\))?: (Video|Audio): (\w+)(.*)", l)):
            k, rest = f"stream {m.group(1)} ", m.group(5)
            out[k + "language"], out[k + "type"], out[k + "codec"] = m.group(2), m.group(3), m.group(4)
            for name, pat in (("size", r", (\d+x\d+)"), ("pixels", r", (\w+)\((?:tv|pc)"), ("range", r", \w+\((tv|pc)"), ("aspect", r"SAR (\S+ DAR [\d:]+)"), ("fps", r", ([\d.k]+) fps"),
                              ("tbr", r", ([\d.k]+) tbr"), ("tbn", r", ([\d.k]+) tbn"), ("rate", r", (\d+) Hz"), ("layout", r"Hz, ([^,]+)"), ("kb/s", r", (\d+) kb/s")):
                f = re.search(pat, rest)
                out[k + name] = f.group(1) if f else None
    return out


def compare_banner(a, r, tol):
    A, R = banner(a), banner(r)
    for k in {**A, **R}:
        x, y = A.get(k), R.get(k)
        if k.endswith("kb/s") and x and y and abs(int(x) - int(y)) <= max(1, 0.01 * int(x)):
            continue
        if x != y and not (isinstance(x, float) and isinstance(y, float) and abs(x - y) <= tol.get("time", 0.02)) and k not in tol.get("ignore_keys", []):
            return False, f"banner: {k}: ffmpeg {x!r} vs retina {y!r}", 1
    return True, f"banner: {len(A)} facts match", len(A)


def compare_probe(fa, rt, entries, tol):
    """`ffprobe -show_entries <entries>` of every output file of both arms."""
    n = 0
    for f in fa["outputs"]:
        a, r = (sh(["ffprobe", "-v", "error", "-show_entries", entries, "-of", "json", os.path.join(x["dir"], f)]).stdout for x in (fa, rt))
        n += sum(1 for _ in flatten(json.loads(a or "{}")))
        o, d = compare_stdout(a, r, tol)
        if not o:
            return False, f"{f}: {entries}: {d}", n
    return True, f"{entries}: {n} values match", n


def compare_runs(fa, rt, case, tol):
    """Whether Retina's run `rt` matches FFmpeg's run `fa` within the case's tolerances.
    Returns (matches, details, how many things were compared, over the size limit)."""
    details, ok, n, size_fail = [], True, 0, False
    checks = case.get("check", ["files"])
    if ("files" in checks or "raw" in checks or any(c.startswith("probe:") for c in checks)) and fa["outputs"] != rt["outputs"]:
        return False, [f"files {fa['outputs'][:4]} vs {rt['outputs'][:4]}"], 1, False
    if "files" in checks:
        for f in fa["outputs"]:
            ext = f.rsplit(".", 1)[-1].lower()
            pa, pr = os.path.join(fa["dir"], f), os.path.join(rt["dir"], f)
            if ext in VIDEO_EXT or ext in IMAGE_EXT:
                o, d = compare_visual(pa, pr, tol)
                n += not d.startswith(("no video stream", "0 frames"))
                if "start" in tol:
                    # The file's timeline: format and stream start times within `start` s.
                    sa, sr = start_times(pa), start_times(pr)
                    same = sa is not None and sr is not None and len(sa) == len(sr) and all(
                        ka == kr and (va is None) == (vr is None) and (va is None or abs(va - vr) <= tol["start"]) for (ka, va), (kr, vr) in zip(sa, sr))
                    o &= same
                    d += f"; start {'same' if same else f'ffmpeg {sa} vs retina {sr}'}"
                sound = [any(s.get("codec_type") == "audio" for s in probe_json(p).get("streams", [])) for p in (pa, pr)]
                if sound[0] != sound[1]:
                    o = False
                    d += "; audio only in " + ("FFmpeg's file" if sound[0] else "Retina's file")
                elif o and sound[0]:
                    o, d2 = compare_audio(pa, pr, tol)
                    n += not d2.startswith("0 samples")
                    d += "; audio " + d2
            elif ext in AUDIO_EXT:
                o, d = compare_audio(pa, pr, tol)
                n += not d.startswith("0 samples")
            else:
                ta, tr = read(pa), read(pr)
                o, d = compare_stdout(ta, tr, tol)
                n += bool(ta.strip())
            if "max_bytes" in tol:
                # -fs: Retina's file must keep to the limit (FFmpeg's overshoots by the
                # frames its encoder still holds when the muxer sees the size).
                sa, sr = os.path.getsize(pa), os.path.getsize(pr)
                if sr > tol["max_bytes"]:
                    o, size_fail = False, True
                d += f"; sizes ffmpeg {sa} / retina {sr} bytes (retina at most {tol['max_bytes']})"
            ok &= o
            details.append(f"{f}: {d}")
    if "codecs" in checks:
        # The same streams with the same codecs (and pixel formats): a stream copy must copy
        # (AAC stays AAC), not re-encode to something else.
        for f in fa["outputs"]:
            if f not in rt["outputs"]:
                continue
            sig = lambda p: [(x.get("codec_type"), x.get("codec_name"), x.get("pix_fmt")) for x in probe_json(p).get("streams", [])]
            sa, sr = sig(os.path.join(fa["dir"], f)), sig(os.path.join(rt["dir"], f))
            if sa != sr:
                ok = False
            n += bool(sa)
            details.append(f"{f}: codecs {'same' if sa == sr else f'ffmpeg {sa} vs retina {sr}'}")
    if "raw" in checks:
        # Raw pictures (-f rawvideo): the same length, each byte within raw_max_err, at most
        # raw_frac of them different.
        for f in fa["outputs"]:
            a_, r_ = read(os.path.join(fa["dir"], f), "rb"), read(os.path.join(rt["dir"], f), "rb")
            n += bool(a_)
            if len(a_) != len(r_):
                ok = False
                details.append(f"{f}: {len(a_)} vs {len(r_)} bytes")
                continue
            diffs = [abs(x - y) for x, y in zip(a_, r_) if x != y]
            worst, frac = max(diffs, default=0), len(diffs) / max(1, len(a_))
            if "raw_psnr" in tol:
                o = psnr_fast(a_, r_) >= tol["raw_psnr"]
            else:
                o = worst <= tol.get("raw_max_err", 0) and frac <= tol.get("raw_frac", 1.0)
            ok &= o
            details.append(f"{f}: {len(a_)} bytes, max diff {worst}, {frac:.4%} differ, PSNR {psnr_fast(a_, r_):.1f} dB")
    if "stdout" in checks:
        o, d = compare_stdout(fa["stdout"], rt["stdout"], tol)
        n += bool(fa["stdout"].strip())
        ok &= o
        details.append("stdout: " + d)
    if "json:stderr" in checks:
        ja = last_json(fa["stderr"])
        o, d = compare_stdout(ja, last_json(rt["stderr"]), tol) if ja else (False, "no JSON on FFmpeg's stderr")
        n += bool(ja)
        ok &= o
        details.append("json: " + d)
    for c in checks:
        if c.startswith("log:"):
            o, d = compare_log(fa["stderr"], rt["stderr"], c[4:], tol)
            n += ": 0 lines match" not in d
            ok &= o
            details.append(d)
    if "banner" in checks:
        o, d, k = compare_banner(fa["stderr"], rt["stderr"], tol)
        n += k
        ok &= o
        details.append(d)
    for c in checks:
        if c.startswith("probe:"):
            o, d, k = compare_probe(fa, rt, c[6:], tol)
            n += k
            ok &= o
            details.append(d)
    if "exit" in checks or (fa["rc"] != 0 and n == 0):
        # A command that must fail in both (`expect_fail`), or a row that says so: only the exit status is the same (a list of encoders differs).
        n += 1
        details.append(f"exit status {fa['rc']} and {rt['rc']}, output not compared")
    return ok, details, n, size_fail


def run_case(case, clips, retina, cpus, keep):
    """Run one corpus row on one clip. Returns a result dict."""
    clip = case["clip"]
    work = os.path.join(WORK, f"{case['id']}__{clip}")
    shutil.rmtree(work, ignore_errors=True)
    res = dict(id=case["id"], row=case.get("row", 0), family=FAMILIES.get(case.get("row", 0), "?"), clip=clip, cmd=case["cmd"], timing=None,
               ratio=0, tok_ffmpeg=0, tok_retina=0, wall_ffmpeg=0, wall_retina=0)
    checks = case.get("check", ["files"])
    if not checks or not all(map(known_check, checks)):
        res.update(status="HARNESS_ERROR", detail=f"check = {checks}: name what to compare ({', '.join(CHECKS)}, log:<filter>, probe:<entries>)")
        return res
    if "exit" in checks and len(checks) > 1:
        res.update(status="HARNESS_ERROR", detail="check exit stands alone")
        return res

    fail = case.get("expect_fail")
    if fail and not (isinstance(fail, dict) and {"ffmpeg", "retina", "says"} <= set(fail)):
        res.update(status="HARNESS_ERROR", detail="expect_fail = { ffmpeg = [codes], retina = [codes], says = regex }: say how each tool fails")
        return res
    if "detail" in case.get("deviation_limit", {}):
        res.update(status="HARNESS_ERROR", detail="deviation_limit cannot be a diagnostic text: give numbers that the outputs are compared with")
        return res

    def run_one(arm, k):
        """Run `arm` (ffmpeg or retina) for the k-th time, in its own directory work/<arm><k>:
        the exit code, the output, the time and the files of that run, kept together."""
        d = os.path.join(work, f"{arm}{k}")
        os.makedirs(d)
        links = {}
        for ph, name in (("{in}", clip), ("{in2}", case.get("clip2") or clip)):
            ext = clips[name].rsplit(".", 1)[-1]
            ln = f"{'in' if ph == '{in}' else 'in2'}.{ext}"
            os.symlink(clips[name], os.path.join(d, ln))
            links[ph] = ln
        for fname, body in case.get("files", {}).items():
            with open(os.path.join(d, fname), "w") as f:
                f.write(body.replace("{in}", links["{in}"]).replace("{in2}", links["{in2}"]))
        def subst(cmd):
            for ph, ln in links.items():
                cmd = cmd.replace(ph, ln)
            return cmd
        made = set()
        if case.get("setup"):
            # Inputs the command needs (an image sequence, a cut): made by FFmpeg in both arms.
            before = set(outputs_in(d, set()))
            r0 = run_arm(shlex.split(subst(case["setup"])), d, cpus)
            if r0["rc"]:
                how = died("ffmpeg", r0)
                return dict(setup_fail="setup" + (f" ended by {how}: " if how else ": ") + (r0["stderr"].strip().splitlines() or ["?"])[-1][:200])
            made = set(outputs_in(d, set())) - before
        argv = shlex.split(subst(case["cmd"]))
        if arm == "retina":
            argv = retina_argv(argv, retina)
        r = run_arm(argv, d, cpus)
        r["outputs"] = outputs_in(d, set(links.values()) | set(case.get("files", {})) | made)
        r["dir"], r["run"] = d, k
        return r

    last_line = lambda r: (r["stderr"].strip().splitlines() or ["?"])[-1][:200]
    runs = {"ffmpeg": [], "retina": []}

    def add(arm):
        """One more run of `arm`; the result when it settles the case (a failure), else None."""
        r = run_one(arm, len(runs[arm]) + 1)
        if "setup_fail" in r:
            return dict(status="ORACLE_FAIL", detail=r["setup_fail"])
        runs[arm].append(r)
        first = runs["ffmpeg"][0]
        how = died(arm, r)
        if how:
            return dict(status="ORACLE_FAIL" if arm == "ffmpeg" else "ERROR", detail=f"{arm} (run {r['run']}) ended by {how}: {last_line(r)}")
        fail = case.get("expect_fail")
        if fail and r["rc"] not in fail[arm]:
            return dict(status="ORACLE_FAIL" if arm == "ffmpeg" else "ERROR", detail=f"rc {r['rc']} (run {r['run']}), expected {fail[arm]}: {last_line(r)}")
        if fail and arm == "retina" and not re.search(fail["says"], r["stderr"]):
            return dict(status="ERROR", detail=f"rc {r['rc']} as expected, without the diagnostic /{fail['says']}/: {last_line(r)}")
        if arm == "retina" and case.get("refuses"):
            left = [f for f in r["outputs"]]
            if r["rc"] == UNSUPPORTED_RC and re.search(case["refuses"], r["stderr"]) and not left:
                return dict(status="REFUSED", detail=last_line(r))
            return dict(status="ERROR", detail=f"expected a refusal (rc {UNSUPPORTED_RC}, /{case['refuses']}/, no file), got rc {r['rc']}, files {left}: {last_line(r)}")
        if arm == "ffmpeg" and r["rc"] != 0 and not case.get("expect_fail"):
            return dict(status="ORACLE_FAIL", detail=f"rc {r['rc']}: {last_line(r)}")
        if arm == "ffmpeg" and (r["rc"] != 0) != (first["rc"] != 0):
            return dict(status="ORACLE_FAIL", detail=f"run {r['run']} ended with rc {r['rc']}, run 1 with rc {first['rc']}")
        if arm == "retina" and r["rc"] == UNSUPPORTED_RC:
            return dict(status="UNSUPPORTED", detail=last_line(r))
        if arm == "retina" and (r["rc"] != 0) != (first["rc"] != 0):
            return dict(status="ERROR", detail=f"rc {r['rc']} (run {r['run']}; FFmpeg's rc {first['rc']}): {last_line(r)}")
        return None

    def measure():
        """Wall times: the faster of the runs (short commands run twice, to keep timer noise out
        of the ratio). What an agent reads: the first run."""
        if not runs["ffmpeg"] or not runs["retina"]:
            return
        for arm in runs:
            res[f"wall_{arm}"] = min(r["wall"] for r in runs[arm])
            res[f"peak_mib_{arm}"] = max(r.get("peak", 0) for r in runs[arm]) >> 20
            r = runs[arm][0]
            t = (len(r["stdout"]) + len(r["stderr"])) / 4
            for f in r["outputs"]:
                if f.rsplit(".", 1)[-1].lower() in IMAGE_EXT:
                    t += image_tokens(os.path.join(r["dir"], f))
            res[f"tok_{arm}"] = round(t)
        res["ratio"] = res["wall_retina"] / max(res["wall_ffmpeg"], 1e-6)

    for arm in ("ffmpeg", "retina"):
        end = add(arm)
        if not end and (case.get("repeat_video") or (runs[arm][0]["wall"] < 2.0 and case.get("repeat", True))):
            end = add(arm)
        if end:
            measure()
            res.update(end)
            return res
    measure()

    # For rows with fixed encoder settings, require identical decoded pictures on
    # repeat. Container identifiers and timestamps can differ between runs.
    if name := case.get("repeat_video"):
        for arm, repeats in runs.items():
            hashes = []
            for run in repeats:
                path = os.path.join(run["dir"], name)
                video = next((s for s in probe_json(path).get("streams", []) if s["codec_type"] == "video"), None)
                frames = frames_of(path, video["width"], video["height"]) if video else []
                hashes.append(hashlib.sha256(b"".join(frames)).hexdigest() if frames else None)
            res[f"frames_{arm}"] = hashes
        for arm in runs:
            hashes = res[f"frames_{arm}"]
            if not all(hashes) or len(set(hashes)) != 1:
                res.update(status="MISMATCH", detail=f"{name}: {arm} runs 1 and 2 have missing or different decoded pictures: {hashes}")
                return res

    tol = dict(case.get("tol", {}))
    # Per-clip overrides (`tol_clip = { food24 = { max_err = 0.002 } }`): FFmpeg's native Opus
    # decoder and libopus differ by up to 1e-3 on the Opus clips, not the filters.
    tol.update(case.get("tol_clip", {}).get(clip, {}))
    known = {}

    def compare(a, b):
        """compare_runs, once per pair of different results (a tool usually repeats itself)."""
        def first_like(r):
            arm = "retina" if r in runs["retina"] else "ffmpeg"
            return next((arm, q["run"]) for q in runs[arm] if q is r or same_bytes(q, r, checks))
        k = (first_like(a), first_like(b))
        if k not in known:
            known[k] = compare_runs(a, b, case, tol)
        return known[k]

    pairs = [(f, r) for f in runs["ffmpeg"] for r in runs["retina"]]
    failed = next(((f, r) for f, r in pairs if not compare(f, r)[0]), None)
    # A documented difference has a limit too: past it, it is another difference.
    limit = case.get("deviation_limit")
    if case.get("deviation") and not limit:
        res.update(status="HARNESS_ERROR", detail="deviation without deviation_limit: say how far the difference may go")
        return res
    # Report the pair that actually broke the exception bound, even if an earlier
    # pair failed the nominal threshold but stayed inside the exception.
    outside = None
    if limit:
        outside = next(((f, r) for f, r in pairs if not compare(f, r)[0] and not compare_runs(f, r, case, {**tol, **limit})[0]), None)
    within = limit and outside is None
    f, r = outside or failed or pairs[0]
    ok, details, n, size_fail = compare(f, r)
    size_fail = any(compare(f, r)[3] for f, r in pairs)
    details = list(details)
    if n == 0 and not case.get("empty_ok"):
        res.update(status="HARNESS_ERROR", detail="nothing was compared (both tools gave no frame, sample or line): " + "; ".join(details))
        return res
    status = None
    if failed and not within:
        # FFmpeg, the oracle, can disagree with itself (thread races in its audio graph, a
        # decoder message printed inside a log line). More runs of both settle whose it is.
        while len(runs["ffmpeg"]) < 4 or len(runs["retina"]) < 2:
            end = add("ffmpeg" if len(runs["ffmpeg"]) < 4 else "retina")
            if end:
                res.update(end)
                return res
        measure()
        matches = [[compare(f, r)[0] for r in runs["retina"]] for f in runs["ffmpeg"]]
        oracle_agrees = all(compare(runs["ffmpeg"][0], f)[0] for f in runs["ffmpeg"][1:])
        retina_agrees = all(compare(runs["retina"][0], r)[0] for r in runs["retina"][1:])
        hits = sum(1 for m in matches if all(m))
        res["oracle_runs"], res["oracle_matches"] = len(matches), hits
        if waived(matches, oracle_agrees, retina_agrees):
            status = "ORACLE_UNSTABLE"
            details.insert(0, f"ORACLE_UNSTABLE: FFmpeg's {len(matches)} runs disagree among themselves beyond the tolerance, "
                              f"Retina's {len(runs['retina'])} runs agree; Retina matches {hits} of FFmpeg's runs")
        else:
            details.insert(0, f"Retina matches {hits} of {len(matches)} FFmpeg runs; FFmpeg's runs {'agree' if oracle_agrees else 'disagree'}, "
                              f"Retina's {'agree' if retina_agrees else 'disagree'}; FFmpeg run {f['run']} vs Retina run {r['run']}")
    res["detail"] = "; ".join(details)
    if res["ratio"] > case.get("max_ratio", 1.0) and res["wall_ffmpeg"] > 0.05:
        res["timing"] = "SLOW"
    if status:
        res["status"] = status
    elif failed and within and not size_fail:
        # A documented, deliberate difference (FFmpeg's behaviour is inexact there).
        res["status"] = "DEVIATION"
        res["detail"] = case["deviation"] + " | " + res["detail"]
    elif failed:
        res["status"] = "MISMATCH"
        if limit:
            res["detail"] = f"past the limit of its documented difference ({limit}): " + res["detail"]
    else:
        res["status"] = res["timing"] or "PASS"
    if not keep and res["status"] in ("PASS", "SLOW"):
        shutil.rmtree(work, ignore_errors=True)
    return res


# ---------------------------------------------------------------- fuzz

def fuzz_cases(n, seed):
    """Random valid filter chains over the supported video filters, as FFmpeg commands."""
    rnd = random.Random(seed)
    names = [c for c in CLIP_NAMES if c not in ("audio_wav", "audio_f32")]
    out = []
    for k in range(n):
        chain = []
        for _ in range(rnd.randint(1, 4)):
            f = rnd.choice(["scale", "crop", "fps", "select_n", "select_t", "trim", "setpts", "hflip", "vflip", "transpose"])
            if f == "scale":
                chain.append(f"scale={rnd.choice([160, 320, 480, 640])}:{rnd.choice([-2, -1, 120, 240])}")
            elif f == "crop":
                chain.append(f"crop=iw/{rnd.choice([2, 3, 4])}:ih/{rnd.choice([2, 3, 4])}:{rnd.randint(0, 64)}:{rnd.randint(0, 64)}")
            elif f == "fps":
                chain.append(f"fps={rnd.choice([1, 2, 5, 10, 12])}")
            elif f == "select_n":
                chain.append(f"select='not(mod(n\\,{rnd.choice([3, 5, 7, 10])}))'")
            elif f == "select_t":
                a = round(rnd.uniform(0, 3), 2)
                chain.append(f"select='between(t\\,{a}\\,{a + rnd.choice([0.5, 1, 2])})'")
            elif f == "trim":
                chain.append(f"trim=start_frame={rnd.randint(0, 20)}:end_frame={rnd.randint(25, 80)}")
            elif f == "setpts":
                chain.append("setpts=PTS-STARTPTS")
            elif f == "transpose":
                chain.append(f"transpose={rnd.randint(0, 3)}")
            else:
                chain.append(f)
        out_kind = rnd.choice(["png", "mp4", "null"])
        vf = ",".join(chain)
        if out_kind == "png":
            cmd = f"ffmpeg -hide_banner -v error -i {{in}} -vf \"{vf}\" -frames:v 1 out.png"
        elif out_kind == "mp4":
            cmd = f"ffmpeg -hide_banner -v error -i {{in}} -vf \"{vf},scale=trunc(iw/2)*2:trunc(ih/2)*2\" -an -c:v libx264 -crf 18 -frames:v 30 out.mp4"
        else:
            cmd = f"ffmpeg -hide_banner -i {{in}} -vf \"{vf},showinfo\" -an -f null -"
        tol = {"psnr": 30, "time": 0.002}
        if out_kind == "null":
            tol["ignore_keys"] = ["pos", "checksum", "plane_checksum", "mean", "stdev", "iskey", "type", "fmt", "sar", "s", "duration", "duration_time",
                                  "i", "color_range", "color_space", "color_primaries", "color_transfer", "color_trc", "crop"]
        # showinfo is the last filter of the chain: its instance index.
        log = f"log:Parsed_showinfo_{len(chain)}"
        out.append(dict(id=f"fuzz-{seed}-{k}", row=0, cmd=cmd, clip=rnd.choice(names), tol=tol,
                        check=["files"] if out_kind != "null" else [log], fuzz=True))
    return out


def fuzz_audio_cases(n, seed):
    """Random valid chains of the supported audio filters, as FFmpeg commands writing WAV
    (samples compared) or measuring to the log."""
    rnd = random.Random(seed)
    names = ["food24", "iceland", "audio_wav", "audio_f32", "h264_1080", "flamingos"]
    out = []
    for k in range(n):
        chain = []
        for _ in range(rnd.randint(1, 4)):
            f = rnd.choice(["volume", "volume_db", "volume_expr", "afade", "atrim", "asetpts", "aresample", "highpass", "lowpass",
                            "equalizer", "bass", "treble", "pan", "adelay", "apad", "atempo", "aformat", "asetnsamples", "acompressor_none"])
            if f == "volume":
                chain.append(f"volume={rnd.choice([0.25, 0.5, 0.8, 1.5, 2])}")
            elif f == "volume_db":
                chain.append(f"volume={rnd.choice([-12, -6, -3, 3, 6])}dB")
            elif f == "volume_expr":
                chain.append(f"volume='if(lt(t,{rnd.choice([1, 2, 3])}),{rnd.choice([0.2, 0.5])},1)':eval=frame")
            elif f == "afade":
                chain.append(f"afade=t={rnd.choice(['in', 'out'])}:st={rnd.choice([0, 0.5, 1, 2.5])}:d={rnd.choice([0.5, 1, 2])}:curve={rnd.choice(['tri', 'qsin', 'exp', 'log', 'hsin', 'cub'])}")
            elif f == "atrim":
                a = round(rnd.uniform(0, 2), 2)
                chain.append(f"atrim=start={a}:end={a + rnd.choice([0.5, 1, 2.5])}")
            elif f == "asetpts":
                chain.append("asetpts=PTS-STARTPTS")
            elif f == "aresample":
                chain.append(f"aresample={rnd.choice([8000, 16000, 22050, 44100, 48000])}")
            elif f in ("highpass", "lowpass"):
                chain.append(f"{f}=f={rnd.choice([100, 300, 1000, 3000, 6000])}")
            elif f == "equalizer":
                chain.append(f"equalizer=f={rnd.choice([250, 1000, 4000])}:t=q:w={rnd.choice([0.5, 1, 2])}:g={rnd.choice([-6, -3, 3, 6])}")
            elif f in ("bass", "treble"):
                chain.append(f"{f}=g={rnd.choice([-6, 3, 6])}")
            elif f == "pan":
                chain.append(rnd.choice(["pan=mono|c0=0.5*c0+0.5*c1", "pan=stereo|c0=c1|c1=c0", "pan=stereo|c0<c0+c1|c1<c0+c1"]))
                if "mono" in chain[-1]:
                    chain.append("aformat=channel_layouts=stereo")
            elif f == "adelay":
                chain.append(f"adelay={rnd.choice([10, 100, 500])}|{rnd.choice([0, 10, 100])}")
            elif f == "apad":
                chain.append(f"apad=pad_dur={rnd.choice([0.1, 0.5, 1])}")
            elif f == "atempo":
                chain.append(f"atempo={rnd.choice([0.5, 0.75, 1.25, 1.5, 2])}")
            elif f == "aformat":
                # aformat inside a graph moves FFmpeg's conversion upstream (see the
                # aformat-hoist regression row); the generator resamples explicitly.
                chain.append(f"aresample={rnd.choice([16000, 44100, 48000])}")
            elif f == "asetnsamples":
                chain.append(f"asetnsamples=n={rnd.choice([256, 1000, 2400])}")
            else:
                chain.append("anull")
        af = ",".join(chain)
        kind = rnd.choice(["wav", "wav", "volumedetect", "astats"])
        lossy = {"food24": {}, "iceland": {}, "flamingos": {}, "h264_1080": {}}
        if kind == "wav":
            cmd = f"ffmpeg -hide_banner -v error -y -i {{in}} -vn -af \"{af}\" out.wav"
            # atempo's splices follow correlation peaks: float inputs one rounding apart can
            # move one (see atempo's corpus rows), so its chains compare the envelope.
            check, tol = ["files"], ({"env_db": 3.0, "samples": 600} if "atempo" in af else {"max_err": 0.002, "samples": 0})
        elif kind == "volumedetect":
            cmd = f"ffmpeg -hide_banner -vn -i {{in}} -af \"{af},volumedetect\" -f null -"
            # mean and max volume; the histogram's counts move by one or two where a float
            # rounds across an s16 step.
            check, tol = ["log:Parsed_volumedetect_" + str(len(chain))], {"rel": 0.002, "ignore_keys_re": "histogram_"}
        else:
            cmd = f"ffmpeg -hide_banner -vn -i {{in}} -af \"{af},astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=rms.txt\" -f null -"
            check, tol = ["files"], {"rel": 0.002, "time": 0.000001, "floor": -100}
            # Lossy sources: the decoders differ in the quietest levels and in the Opus clip's
            # damaged packet.
            lossy = {c: {"rel": 0.01, "floor": -60} for c in lossy}
        clip = rnd.choice(names)
        case = dict(id=f"fuzz-a{seed}-{k}", row=0, cmd=cmd, clip=clip, tol=dict(tol, **lossy.get(clip, {})), check=check, fuzz=True)
        out.append(case)
    return out


def fuzz_cases_encode(n, seed):
    """Family C: random encode/export commands (encoder options, containers, palettes)."""
    rnd = random.Random(seed)
    names = [c for c in CLIP_NAMES if c != "audio_wav"]
    out = []
    for k in range(n):
        pre = []
        if rnd.random() < 0.4:
            pre += ["-ss", str(round(rnd.uniform(0, 2), 2))]
        vf = [f"scale={rnd.choice([160, 320, 480, 640])}:-2"]
        if rnd.random() < 0.3:
            vf.append(f"fps={rnd.choice([5, 10, 12, 15, 24])}")
        if rnd.random() < 0.1:
            # Before the scale, as agents write it (after it, swscale's rounding decides the pick).
            vf.insert(0, "thumbnail=n=10")
        if rnd.random() < 0.15:
            vf.append(rnd.choice(["setparams=colorspace=bt709:range=tv", "format=gbrp", "scale=out_color_matrix=bt709:out_range=tv", "hflip"]))
        kind = rnd.choice(["mp4", "mp4", "webm", "mkv", "gif", "gifpal"])
        post = ["-t", str(rnd.choice([1, 1.5, 2, 3]))]
        tol = {"psnr": 28, "max_err": 0.5, "samples": 8192, "frames": 1}
        if kind == "mp4":
            enc = ["-c:v", "libx264"]
            r = rnd.random()
            # Rates where both encoders are close to the source: two lossy encodes are only
            # comparable frame by frame there (regressions.toml has the low-rate cases).
            if r < 0.4:
                enc += ["-crf", str(rnd.choice([16, 18, 20, 23]))]
            elif r < 0.6:
                b = rnd.choice(["2M", "4M"])
                enc += ["-b:v", b, "-maxrate", b, "-bufsize", "2M"]
            if rnd.random() < 0.5:
                enc += ["-preset", rnd.choice(["ultrafast", "veryfast", "medium", "slow"])]
            if rnd.random() < 0.3:
                enc += ["-g", str(rnd.choice([1, 12, 30, 60]))]
            if rnd.random() < 0.3:
                enc += ["-profile:v", rnd.choice(["baseline", "main", "high"])]
            enc += ["-pix_fmt", "yuv420p"]
            if rnd.random() < 0.5:
                enc += ["-c:a", rnd.choice(["aac", "libopus"])]
            else:
                enc += ["-an"]
            if rnd.random() < 0.3:
                enc += ["-movflags", "+faststart"]
            if rnd.random() < 0.2:
                enc += ["-metadata", "title=fuzz"]
            outn = "out.mp4"
        elif kind in ("webm", "mkv"):
            v = rnd.choice(["libvpx-vp9", "libvpx-vp9", "libvpx"]) if kind == "webm" else rnd.choice(["libx264", "libvpx-vp9"])
            enc = ["-c:v", v]
            if v.startswith("libvpx"):
                # -pix_fmt yuv420p: FFmpeg would keep a 10-bit source in 10 bits (VP9 profile 2).
                enc += ["-deadline", "realtime", "-cpu-used", str(rnd.choice([5, 6, 8])), "-pix_fmt", "yuv420p"]
                if v == "libvpx-vp9" and rnd.random() < 0.5:
                    enc += ["-crf", str(rnd.choice([20, 24, 30])), "-b:v", "0"]
                else:
                    enc += ["-b:v", rnd.choice(["2M", "3M"])]
            else:
                enc += ["-crf", "20"]
            enc += ["-c:a", "libopus"] if rnd.random() < 0.6 else ["-an"]
            outn = f"out.{kind}"
            tol["psnr"] = 26
        elif kind == "gif":
            # No palette: FFmpeg dithers to fixed bgr8, retina quantises each frame (a documented
            # deviation); the luma comparison keeps 18 dB for that.
            enc = []
            outn = "out.gif"
            tol = {"psnr": 18, "frames": 1}
        else:
            dither = rnd.choice(["sierra2_4a", "bayer:bayer_scale=2", "floyd_steinberg", "none"])
            chain = ",".join(vf) + f",split[a][b];[a]palettegen=max_colors={rnd.choice([16, 64, 128, 256])}[p];[b][p]paletteuse=dither={dither}"
            cmd = f"ffmpeg -v error -y {' '.join(pre)} -i {{in}} {' '.join(post)} -vf \"{chain}\" out.gif"
            out.append(dict(id=f"fuzzC-{seed}-{k}", row=0, cmd=cmd, clip=rnd.choice(names), tol={"psnr": 20, "frames": 1}, check=["files"], fuzz=True))
            continue
        cmd = f"ffmpeg -v error -y {' '.join(pre)} -i {{in}} {' '.join(post)} -vf \"{','.join(vf)}\" {' '.join(enc)} {outn}"
        out.append(dict(id=f"fuzzC-{seed}-{k}", row=0, cmd=" ".join(cmd.split()), clip=rnd.choice(names), tol=tol, check=["files"], fuzz=True))
    return out


def fuzz_compose_cases(n, seed):
    """Random command lines over family D's filters (geometry, overlay, stacks, transitions)."""
    rnd = random.Random(seed)
    names = [c for c in CLIP_NAMES if c != "audio_wav"]
    trs = ["fade", "fadeblack", "fadewhite", "wipeleft", "wiperight", "wipeup", "wipedown", "slideleft", "slideright",
           "slideup", "slidedown", "dissolve", "circleopen", "circleclose", "circlecrop", "rectcrop", "smoothleft",
           "smoothright", "smoothup", "smoothdown"]
    out = []

    def single():
        f = rnd.choice(["pad", "rotate", "fade", "drawbox", "hflip", "vflip", "transpose", "loop", "tpad", "setsar", "reverse"])
        if f == "pad":
            return rnd.choice([f"pad=iw+{rnd.randint(0, 40) * 2}:ih+{rnd.randint(0, 40) * 2}:{rnd.randint(0, 20) * 2}:{rnd.randint(0, 20) * 2}:color={rnd.choice(['black', 'white', 'red@0.5', '0x336699'])}",
                               "pad='max(iw,ih)':'max(iw,ih)':(ow-iw)/2:(oh-ih)/2", "pad=iw:ih*2:0:-1"])
        if f == "rotate":
            return rnd.choice([f"rotate={rnd.choice(['PI/2', 'PI', '-PI/6', '0.3', 'PI/2:ow=ih:oh=iw', '3*PI/2:ow=ih:oh=iw', 't'])}",
                               f"rotate={round(rnd.uniform(-3, 3), 2)}:c={rnd.choice(['black', 'white'])}:bilinear={rnd.randint(0, 1)}"])
        if f == "fade":
            return rnd.choice([f"fade=in:0:{rnd.randint(1, 40)}", f"fade=out:{rnd.randint(0, 30)}:{rnd.randint(1, 30)}",
                               f"fade=t={rnd.choice(['in', 'out'])}:st={round(rnd.uniform(0, 1.5), 2)}:d={round(rnd.uniform(0.1, 1.5), 2)}"])
        if f == "drawbox":
            return (f"drawbox=x={rnd.randint(-20, 200)}:y={rnd.randint(-20, 200)}:w={rnd.randint(0, 300)}:h={rnd.randint(0, 200)}"
                    f":color={rnd.choice(['red', 'black@0.5', 'white'])}:t={rnd.choice(['fill', '1', '5'])}" + rnd.choice(["", ":enable='between(t,0.3,0.8)'"]))
        if f == "transpose":
            return f"transpose={rnd.randint(0, 3)}"
        if f == "loop":
            return f"loop=loop={rnd.randint(1, 3)}:size={rnd.randint(1, 10)}:start={rnd.randint(0, 10)}"
        if f == "tpad":
            return f"tpad=start={rnd.randint(0, 10)}:stop={rnd.randint(0, 10)}:stop_mode={rnd.choice(['add', 'clone'])}"
        if f == "setsar":
            return "setsar=1"
        if f == "reverse":
            return "trim=end_frame=12,reverse"
        return f

    for k in range(n):
        clip = rnd.choice(names)
        kind = rnd.choice(["chain", "chain", "overlay", "stack", "xstack", "xfade", "concat"])
        # 320 px and up: smaller pictures compare the two arms' H.264 encoders more than the filters.
        w = rnd.choice([320, 480, 640])
        fc = vf = None
        if kind == "chain":
            vf = ",".join([f"scale={w}:-2"] + [single() for _ in range(rnd.randint(1, 3))]) + ",scale=trunc(iw/2)*2:trunc(ih/2)*2"
        elif kind == "overlay":
            opts = rnd.choice(["", ":shortest=1", ":eof_action=pass", ":eof_action=endall", ":enable='between(t,0.2,0.7)'", ":eval=init"])
            x, y = rnd.choice([("10", "10"), ("W-w-10", "H-h-10"), ("(W-w)/2", "(H-h)/2"), ("t*50", "20"), ("-20", "-20"), ("W-30", "5")])
            sec = rnd.choice([f"[0:v]scale={w // 2}:-2,hflip", f"[0:v]trim=end_frame=10,setpts=PTS-STARTPTS,scale={w // 3}:-2"])
            fc = f"{sec}[o];[0:v]scale={w}:-2[m];[m][o]overlay=x='{x}':y='{y}'{opts}"
        elif kind == "stack":
            st = rnd.choice(["hstack", "vstack"])
            fc = f"[0:v]scale={w}:{w // 2},split[a][b];[b]hflip[c];[a][c]{st}" + rnd.choice(["", "=shortest=1"])
        elif kind == "xstack":
            # A layout with a hole needs fill: without it FFmpeg leaves those pixels uninitialised.
            fc = (f"[0:v]scale={w}:{w // 2},split=3[a][b][c];[a][b][c]xstack=inputs=3:layout="
                  + rnd.choice(["0_0|w0_0|0_h0:fill=black", "0_0|0_h0|w0_0:fill=" + rnd.choice(["black", "white"]), "0_0|w0_0|w0+w1_0"]))
        elif kind == "xfade":
            fc = (f"[0:v]scale={w}:{w // 2},fps=25,split[a][b0];[b0]hflip[b];[a][b]xfade=transition={rnd.choice(trs)}:"
                  f"duration={round(rnd.uniform(0.2, 1.0), 2)}:offset={round(rnd.uniform(0, 1.5), 2)}")
        else:
            fc = (f"[0:v]trim=end_frame={rnd.randint(3, 20)},setpts=PTS-STARTPTS,scale={w}:{w // 2},setsar=1[a];"
                  f"[0:v]trim=start_frame=30:end_frame={rnd.randint(31, 50)},setpts=PTS-STARTPTS,scale={w}:{w // 2},setsar=1[b];[a][b]concat=n=2:v=1:a=0")
        src = f'-vf "{vf}"' if vf else f'-filter_complex "{fc}"'
        out_kind = rnd.choice(["mp4", "mp4", "null", "png"])
        if out_kind == "png":
            cmd = f"ffmpeg -hide_banner -v error -i {{in}} {src} -frames:v 1 out.png"
        elif out_kind == "mp4":
            cmd = f"ffmpeg -hide_banner -v error -i {{in}} {src} -an -c:v libx264 -crf 18 -frames:v 40 out.mp4"
        else:
            src = f'-vf "{vf},showinfo"' if vf else f'-filter_complex "{fc},showinfo"'
            cmd = f"ffmpeg -hide_banner -i {{in}} {src} -an -frames:v 40 -f null -"
        if out_kind == "null":
            tol = {"time": 0.002, "ignore_keys": ["pos", "checksum", "plane_checksum", "mean", "stdev", "iskey", "type", "fmt", "sar", "s", "duration", "duration_time"]}
            check = ["log:showinfo"]
        else:
            tol, check = {"psnr": 30}, ["files"]
        out.append(dict(id=f"fuzzd-{seed}-{k}", row=0, cmd=cmd, clip=clip, tol=tol, check=check, fuzz=True))
    return out


# ---------------------------------------------------------------- sources without an end

# FFmpeg's generated sources; every one goes on for ever unless it is given a duration.
SOURCES = {"allrgb", "allyuv", "cellauto", "color", "color_spectrum", "colorchart", "colorspectrum", "ddagrab", "gradients", "haldclutsrc", "life", "mandelbrot",
           "mptestsrc", "nullsrc", "pal100bars", "pal75bars", "perlin", "qrencodesrc", "rgbtestsrc", "sierpinski", "smptebars", "smptehdbars", "testsrc",
           "testsrc2", "yuvtestsrc", "zoneplate", "aevalsrc", "afdelaysrc", "afireqsrc", "afirsrc", "anoisesrc", "anullsrc", "hilbert", "sinc", "sine"}


def split_graph(text, sep):
    """`text` cut at `sep` where FFmpeg's graph syntax cuts it: not in quotes, not after a backslash."""
    out, cur, quoted, skip = [], "", False, False
    for c in text:
        if skip or c == "\\" and not quoted:
            skip = not skip
        elif c == "'":
            quoted = not quoted
        elif c == sep and not quoted:
            out.append(cur)
            cur = ""
            continue
        cur += c
    return [*out, cur]


def endless_in_graph(graph):
    """The sources of a filter graph that have no duration and no trim right behind them. The
    frame count or `-t` of an output is no limit: a filter that waits for the end (palettegen,
    reverse, concat) never lets the output see a frame."""
    bad = []

    def ends(options, keys):
        for o in options:
            k, _, v = o.partition("=")
            v = v.strip("' ")
            if k.strip() in keys and v and not re.match(r"-|[0:.]*[a-z]*$", v):  # neither below zero nor zero
                return True
        return False
    for chain in split_graph(graph, ";"):
        filters = [re.sub(r"^(\s*\[[^\]]*\])*\s*", "", f) for f in split_graph(chain, ",")]
        parts = [(re.split(r"[=@\s\[]", f, maxsplit=1)[0], split_graph(re.sub(r"(\[[^\]]*\]\s*)+$", "", f).partition("=")[2], ":")) for f in filters]
        name, options = parts[0]
        if name not in SOURCES or ends(options, ("d", "duration")):
            continue
        if any(n in ("trim", "atrim") and (ends(o, ("end", "duration", "end_frame", "end_sample", "end_pts")) or len(o) > 1 and "=" not in o[1]) for n, o in parts[1:]):
            continue
        bad.append(filters[0].strip())
    return bad


def endless_sources(cmd, files={}):
    """The generated sources of an FFmpeg command line that never end (`files`: the row's, for a
    graph kept in one)."""
    argv, bad = shlex.split(cmd), []
    lavfi = limited = False
    for k, a in enumerate(argv):
        v = argv[k + 1] if k + 1 < len(argv) else ""
        if a == "-f":
            lavfi = v == "lavfi"
        elif a in ("-t", "-to"):
            limited = True
        elif a == "-i":
            if lavfi and not limited:
                bad += endless_in_graph(v)
            lavfi = limited = False
        elif re.match(r"-/?(filter_complex|lavfi|vf|af|filter)(_script)?(:|$)", a):
            bad += endless_in_graph(files.get(v, "") if a[1] == "/" or "_script" in a else v)
        elif not a.startswith("-") and (k == 0 or not argv[k - 1].startswith("-")):
            lavfi = limited = False  # an output: its options are over
    return bad


# ---------------------------------------------------------------- main

def load_corpus():
    rows = []
    for name in ("corpus.toml", "regressions.toml"):
        p = os.path.join(HERE, name)
        if os.path.exists(p):
            with open(p, "rb") as f:
                rows += tomllib.load(f).get("case", [])
    # Ids name the work directories and the results: two rows with one id race under --jobs.
    seen = set()
    for r in rows:
        if r["id"] in seen:
            sys.exit(f"compat: duplicate row id {r['id']} in corpus.toml/regressions.toml")
        seen.add(r["id"])
        endless = [s for k in ("setup", "cmd") for s in endless_sources(r.get(k, ""), r.get("files", {}))]
        if endless and not str(r.get("endless_source", "")).strip():
            stop(f"row {r['id']} has a source without an end: {'; '.join(endless)}\n  give it a duration (d=), or say why the row needs it: endless_source = \"...\"")
    return rows


def expand(rows, release):
    """One clip per row in the fast suite (spread over the clips by the row id), every listed
    clip in the release suite. Which clips exist plays no part: `preflight` fails on a missing one."""
    cases = []
    for r in rows:
        want = r.get("clips")
        if want is None:
            pool = [c for c in CLIP_NAMES if c not in ("audio_wav", "audio_f32")]
            want = pool if release else [pool[int(hashlib.sha1(r["id"].encode()).hexdigest(), 16) % len(pool)]]
        elif not release:
            want = want[:1]
        if not want:
            sys.exit(f"compat: row {r['id']} lists no clip")
        cases += [dict(r, clip=c) for c in want]
    return cases


def preflight(cases):
    """The clips of every selected case, made where needed; the run stops (exit 2) when a case
    has no input or when there is no case at all: a smaller gate must not look like a passed one."""
    if not cases:
        stop("no case selected (check --family, --only and --clips)")
    known = set(CLIP_NAMES) | {c + "_full" for c in DEV_CLIPS}
    wanted = {}
    for c in cases:
        for n in (c["clip"], c.get("clip2")):
            if n is not None:
                wanted.setdefault(n, []).append(c["id"])
    unknown = sorted(set(wanted) - known)
    if unknown:
        stop("unknown clips: " + "; ".join(f"{n} (rows {', '.join(wanted[n][:5])})" for n in unknown))
    try:
        clips, missing = prepare_clips(wanted)
    except Stopped as e:
        stop(f"could not make the clips: {e}")
    absent = sorted(n for n in wanted if n not in clips)
    if absent:
        rows = sum(1 for c in cases if c["clip"] in absent or c.get("clip2") in absent)
        stop(f"{rows} of {len(cases)} cases have no input clip:\n" + "\n".join(
            f"  {n}: {missing.get(n, 'not made')} ({len(wanted[n])} cases: {', '.join(wanted[n][:4])}{', ...' if len(wanted[n]) > 4 else ''})" for n in absent))
    return clips


def stop(why):
    print("compat: cannot run: " + why, file=sys.stderr)
    sys.exit(2)


def save_regressions(failed):
    p = os.path.join(HERE, "regressions.toml")
    have = open(p).read() if os.path.exists(p) else ""
    with open(p, "a") as f:
        for r in failed:
            rid = "reg-" + r["id"]
            if f'id = "{rid}"' in have:
                continue
            # Family C's fuzz rows land in row 13 so that `--family C` runs them again.
            row = 13 if r["id"].startswith("fuzzC-") else 0
            tol = ", ".join(f"{k} = {json.dumps(v)}" for k, v in r["tol"].items())
            f.write(f'\n[[case]]\nid = "{rid}"\nrow = {row}\ncmd = {json.dumps(r["cmd"])}\nclips = ["{r["clip"]}"]\n'
                    f'check = {json.dumps(r["check"])}\ntol = {{ {tol} }}\n# found by fuzz: {r["detail"][:150]}\n')


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--family", default="all", help="A, B, C, D or all")
    ap.add_argument("--release", action="store_true", help="every clip, full-length clips too")
    ap.add_argument("--retina", default=os.path.join(REPO, "target", "release", "retina"))
    ap.add_argument("--only", default="", help="regex on row ids")
    ap.add_argument("--clips", default="", help="regex on clip names (with --only: re-time some clips of a row)")
    ap.add_argument("--fuzz", type=int, default=0, help="also run N random filter chains")
    ap.add_argument("--seed", type=int, default=int(time.time()) % 100000)
    ap.add_argument("--fuzz-kind", default="video", help="video or audio chains for --fuzz")
    ap.add_argument("--fuzz-set", default="core", choices=["core", "compose"], help="filters the fuzzer combines (compose: family D)")
    ap.add_argument("--jobs", type=int, default=2)
    ap.add_argument("--cpus-per-job", type=int, default=4)
    ap.add_argument("--keep", action="store_true", help="keep work directories of passing rows")
    ap.add_argument("--json", default=os.path.join(CACHE, "last.json"))
    ap.add_argument("--update-baseline", action="store_true")
    ap.add_argument("--check-setup", action="store_true", help="check the reference tools and the Python packages, then stop")
    ap.add_argument("--timing-gate", action="store_true", help="exit 3 when the output passes but a row is SLOW or REGRESSED (listed in any case)")
    ap.add_argument("--max-memory", type=guard.size, help="memory for all the commands that run at once: 8G, 512M (default: RETINA_TEST_MEMORY, else 8G)")
    ap.add_argument("--timeout", type=float, default=guard.TIMEOUT, help="seconds for one command (default: %(default)s)")
    a = ap.parse_args()
    global MEMORY
    MEMORY, guard.TIMEOUT = a.max_memory or guard.default_limit(), a.timeout
    a.retina = os.path.abspath(a.retina)  # the commands run in directories of their own
    if not guard.memory_is_watched():
        print("compat: this system has neither /proc nor ps: the commands have a time limit and no memory limit", file=sys.stderr)
    tools, why = oracle.check("scripts/compat.sh ...")
    if not tools:
        stop(why)
    absent = [f"{p} ({what})" for m, (p, what) in PACKAGES.items() if importlib.util.find_spec(m) is None]
    if absent:
        stop("missing Python packages: " + ", ".join(absent) + "\n  python3 -m pip install -r tests/compat/requirements.txt   (or your system's python3-numpy and python3-pil)")
    if a.check_setup:
        return
    for n, t in tools.items():
        print(f"{n}: {t['path']}: {t['version']}", file=sys.stderr)
    if not os.access(a.retina, os.X_OK):
        stop(f"no retina binary at {a.retina}")
    # Work directories of failed rows are kept for a look; drop those older than two days.
    top = os.path.dirname(WORK)
    if os.path.isdir(top):
        for e in os.listdir(top):
            p = os.path.join(top, e)
            if time.time() - os.path.getmtime(p) > 2 * 86400:
                shutil.rmtree(p, ignore_errors=True)
    rows = [r for r in load_corpus() if a.family == "all" or FAMILIES.get(r.get("row", 0), "?") == a.family]
    if a.only:
        rows = [r for r in rows if re.search(a.only, r["id"])]
    cases = expand(rows, a.release)
    if a.clips:
        cases = [c for c in cases if re.search(a.clips, c["clip"])]
    fuzz = (fuzz_audio_cases if a.fuzz_kind == "audio" else fuzz_compose_cases if a.fuzz_set == "compose"
            else fuzz_cases_encode if a.family == "C" else fuzz_cases)
    cases += fuzz(a.fuzz, a.seed)
    clips = preflight(cases)
    ncpu = os.cpu_count() or 8
    slots = [f"{i * a.cpus_per_job}-{(i + 1) * a.cpus_per_job - 1}" for i in range(a.jobs) if (i + 1) * a.cpus_per_job <= ncpu]
    if not slots:
        stop(f"--jobs {a.jobs} with --cpus-per-job {a.cpus_per_job} does not fit on {ncpu} CPUs")
    import queue
    q = queue.Queue()
    for s in slots:
        q.put(s)

    def one(c):
        s = q.get()
        try:
            return run_case(c, clips, a.retina, s, a.keep)
        except Exception as e:
            return dict(id=c["id"], row=c.get("row", 0), family=FAMILIES.get(c.get("row", 0), "?"), clip=c["clip"], cmd=c["cmd"],
                        status="HARNESS_ERROR", detail=repr(e)[:200], ratio=0, tok_ffmpeg=0, tok_retina=0, wall_ffmpeg=0, wall_retina=0)
        finally:
            q.put(s)

    t0 = time.time()
    with ThreadPoolExecutor(len(slots)) as ex:
        results = list(ex.map(one, cases))
    # Speed gate against the stored baseline (per row and clip).
    bp = os.path.join(HERE, "baseline.json")
    base = json.load(open(bp)) if os.path.exists(bp) else {}
    for r in results:
        k = f"{r['id']}@{r['clip']}"
        b = base.get(k)
        if r["status"] == "PASS" and b and r["wall_retina"] > b * 1.25 and r["wall_retina"] - b > 0.2:
            r["status"] = r["timing"] = "REGRESSED"
            r["detail"] += f"; slower than baseline {b:.2f}s"
    if a.update_baseline:
        for r in results:
            if r["status"] in ("PASS", "SLOW", "REGRESSED"):
                base[f"{r['id']}@{r['clip']}"] = round(r["wall_retina"], 3)
        json.dump(base, open(bp, "w"), indent=1, sort_keys=True)
    by_id = {c["id"]: c for c in cases}
    # Only fresh fuzz failures (a saved regression that fails again is already in the file).
    fuzz_fail = [dict(r, check=by_id[r["id"]]["check"], tol=by_id[r["id"]].get("tol", {})) for r in results
                 if by_id.get(r["id"], {}).get("fuzz") and r["status"] in ("MISMATCH", "ERROR")]
    if fuzz_fail:
        save_regressions(fuzz_fail)
    if os.path.isdir(WORK) and not os.listdir(WORK):
        os.rmdir(WORK)
    os.makedirs(os.path.dirname(a.json), exist_ok=True)
    json.dump(results, open(a.json, "w"), indent=1)
    # What the run compared: the reference tools (path and banner) and this Retina.
    tools["retina"] = dict(path=os.path.abspath(a.retina), version=(oracle.banner(a.retina).splitlines() or [""])[0])
    json.dump(tools, open(os.path.splitext(a.json)[0] + ".tools.json", "w"), indent=1)
    # Table.
    print(f"{'status':11} {'row':>3} {'fam':3} {'id':34} {'clip':14} {'ratio':>6} {'tok r/f':>13}  detail")
    order = {"MISMATCH": 0, "ERROR": 1, "HARNESS_ERROR": 1, "UNSUPPORTED": 1, "ORACLE_FAIL": 1, "REGRESSED": 2, "SLOW": 3, "ORACLE_UNSTABLE": 4, "DEVIATION": 5, "REFUSED": 6, "PASS": 7}
    for r in sorted(results, key=lambda r: (order.get(r["status"], 9), r["row"], r["id"])):
        tok = f"{r['tok_retina']}/{r['tok_ffmpeg']}"
        detail = r.get("detail", "")
        if r["status"] != "MISMATCH":
            detail = detail[:160]
        print(f"{r['status']:11} {r['row']:>3} {r['family']:3} {r['id'][:34]:34} {r['clip'][:14]:14} {r['ratio']:6.2f} {tok:>13}  {detail}")
    from collections import Counter
    c = Counter(r["status"] for r in results)
    sup = [r for r in results if r["status"] in ("PASS", "SLOW", "REGRESSED")]
    gm = math.exp(sum(math.log(max(r["ratio"], 1e-3)) for r in sup) / len(sup)) if sup else float("nan")
    print(f"\n{len(results)} cases in {time.time() - t0:.0f} s: " + ", ".join(f"{k} {v}" for k, v in sorted(c.items())) +
          f"; geometric mean speed ratio of matching rows {gm:.2f} (retina/ffmpeg)")
    sys.exit(report(results, a.timing_gate))


OUTPUT_FAILS = ("MISMATCH", "ERROR", "UNSUPPORTED", "ORACLE_FAIL", "HARNESS_ERROR")


def report(results, timing_gate):
    """Print the output result and the timing result, each with its rows; return the exit status."""
    wrong = [r for r in results if r["status"] in OUTPUT_FAILS]
    late = sorted((r for r in results if r.get("timing")), key=lambda r: -r["ratio"])
    n = {}
    for r in wrong:
        n[r["status"]] = n.get(r["status"], 0) + 1
    print(f"output: {'FAIL' if wrong else 'PASS'} ({len(results) - len(wrong)} of {len(results)} cases accepted" +
          "".join(f", {v} {k}" for k, v in sorted(n.items())) + ")")
    print(f"timing: {'SLOW' if late else 'PASS'} ({len(late)} of {len(results)} cases over their limit)" + (":" if late else ""))
    for r in late:
        print(f"  {r['timing']:9} {r['id']} @ {r['clip']}: {r['wall_retina']:.2f} s / {r['wall_ffmpeg']:.2f} s = {r['ratio']:.2f} (output {r['status'] if r['status'] not in ('SLOW', 'REGRESSED') else 'PASS'})")
    if wrong or not results:
        return 1
    return 3 if late and timing_gate else 0


if __name__ == "__main__":
    main()
