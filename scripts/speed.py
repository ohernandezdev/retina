#!/usr/bin/env python3
"""Speed rows: Retina against FFmpeg, median of N runs, gated on the host's load.

    scripts/speed.py --clips-dir DIR [--corpus DIR] [--runs 5] [--threads 8] [--arms none,auto]
                     [--rows decode,sheet,...] [--clips h264,...] [--max-load 4]
                     [--retina retina=target/release/retina] [--out DIR] [--label NAME]

Make the clips first: `scripts/speed_clips.sh CORPUS_DIR CLIPS_DIR` (H.264, HEVC, VP8 and VP9
at 4K; docs/FOOTAGE.md fetches the corpus). The AV1 row reads `traffic42.webm` from --corpus.
Both default to environment variables: RETINA_SPEED_CLIPS and RETINA_CORPUS.

Each row runs the same command line through `ffmpeg -threads N -filter_threads N` and through
each Retina arm with RETINA_THREADS=N (Retina takes FFmpeg's arguments): arm `none` adds
`-hwaccel none` (CPU only), arm `auto` keeps the default `-hwaccel auto` (it may use the GPU).
Runs alternate between the tools and the median wall time is kept. Before every run the
1-minute load average must be under --max-load; the script waits up to --wait seconds for that,
then marks the row PENDING-TIMING. Writes <out>/<label>.json and prints a table.

Each command runs under a memory limit (RETINA_TEST_MEMORY, 8 GiB by default) and a time limit of
15 minutes; see scripts/guard.py.

Exit status: 0 every arm of every row ran; 1 a command failed (the row says which, with its exit
code and the end of its log, also in the JSON); 2 a clip or an option is missing; 3 nothing
failed but a row is PENDING-TIMING.
"""
import argparse, json, os, shlex, statistics, sys, time

# Clip name -> (directory option, file). scripts/speed_clips.sh makes the first five.
CLIPS = {
    "h264": ("clips_dir", "h264_4k.mp4"),  # aerial-alps2 60 s, x264 medium crf 23
    "h264-gop2s": ("clips_dir", "h264_4k_gop2s.mp4"),  # aerial-alps2 30 s, x264 veryfast, keyint 60 (phone-like)
    "hevc": ("clips_dir", "hevc_4k.mp4"),  # aerial-alps2 60 s, x265 fast crf 26
    "vp8": ("clips_dir", "vp8_4k.webm"),  # drone-spain18, first 30 s (stream copy)
    "vp9": ("clips_dir", "vp9_4k.webm"),  # 4k-coast13, first 30 s (stream copy)
    "av1": ("corpus", "traffic42.webm"),  # a development clip of the corpus, 22 s, 10-bit
}

ROWS = {
    # Every frame decoded, nothing else.
    # (`setpts=PTS`: into a null output, through no filter or only per-frame ones that Retina
    # runs on the decoder threads, Retina decodes nothing: the index has the count.)
    "decode": "-hide_banner -v error -an -i {in} -map 0:v:0 -vf setpts=PTS -f null -",
    # The winning recipe of the FFmpeg agents (corpus row sheet-every-step), verbatim.
    "sheet": "-hide_banner -v error -an -i {in} -vf \"select='isnan(prev_selected_t)+gte(t-prev_selected_t\\,0.5)',scale=400:-2,"
             "drawtext=text='%{{pts\\:hms}}':x=6:y=6:fontsize=20:fontcolor=white:box=1:boxcolor=black@0.6,tile=4x4:padding=4:margin=4\" "
             "-fps_mode vfr -frames:v 1 -update 1 {out}/sheet.png",
    # A sheet over the whole clip: one frame every 2 s.
    "sheet-all": "-hide_banner -v error -an -i {in} -vf \"fps=1/2,scale=320:-2,drawtext=text='%{{pts\\:hms}}':x=6:y=6:fontsize=20:fontcolor=white,"
                 "tile=8x8\" -frames:v 1 -update 1 {out}/all.png",
    # One frame from the middle.
    "seek": "-hide_banner -v error -ss {mid} -i {in} -frames:v 1 -update 1 {out}/mid.png",
    # Whole-file detectors (corpus rows scdet-null, blackdetect, qa-freezedetect).
    "scdet": "-hide_banner -v error -an -i {in} -vf \"scale=480:-2,scdet=threshold=10\" -f null -",
    "black": "-hide_banner -v error -an -i {in} -vf \"scale=320:-2,blackdetect=d=0:pix_th=0.1\" -f null -",
    "freeze": "-hide_banner -v error -an -i {in} -vf \"scale=320:-2,freezedetect=n=-60dB:d=0.5\" -f null -",
}


sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import guard, oracle


def load1():
    with open("/proc/loadavg") as f:
        return float(f.read().split()[0])


def stop(why):
    print("speed: " + why, file=sys.stderr)
    sys.exit(2)


def duration(path):
    r = guard.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path])
    try:
        d = float(r.stdout.strip())
    except ValueError:
        d = 0.0
    if r.returncode or not d > 0:
        stop(f"ffprobe gives no duration for {path} ({r.limit or f'rc {r.returncode}'}): {r.stderr.decode(errors='replace').strip()[-200:]}")
    return d


def arguments(row, **values):
    """The argv of a row: split first, then the paths put into their arguments, so a path with
    spaces, quotes or backslashes stays one argument."""
    return [a.format(**values) for a in shlex.split(ROWS[row])]


def run(argv, env):
    """Wall seconds, exit code, the end of stderr and the peak RSS in MiB (of the largest
    process the command ran, wrappers included). The memory and time limits of scripts/guard.py
    apply: a command stopped there is a failure."""
    r = guard.run(argv, env=env)
    err = r.stderr.decode(errors="replace")[-400:]
    return r.wall, r.returncode, f"stopped at {r.limit}: {err}" if r.limit else err, r.maxrss / (1 << 20)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--rows", default=",".join(ROWS))
    ap.add_argument("--clips", default=",".join(CLIPS))
    ap.add_argument("--clips-dir", default=os.environ.get("RETINA_SPEED_CLIPS"), help="the clips scripts/speed_clips.sh made (env RETINA_SPEED_CLIPS)")
    ap.add_argument("--corpus", default=os.environ.get("RETINA_CORPUS"), help="the footage corpus, for the AV1 clip (env RETINA_CORPUS)")
    ap.add_argument("--threads", type=int, default=8, help="FFmpeg -threads/-filter_threads and Retina's RETINA_THREADS")
    ap.add_argument("--arms", default="none,auto", help="Retina arms: none (-hwaccel none, CPU only), auto (the default -hwaccel auto)")
    ap.add_argument("--max-load", type=float, default=4.0, help="gate each run on the 1-minute load (0: no gate, record it)")
    ap.add_argument("--wait", type=float, default=600.0)
    ap.add_argument("--retina", default="retina=" + os.path.join(os.path.dirname(__file__), "..", "target", "release", "retina"),
                    help="NAME=PATH[,NAME=PATH...]: Retina builds, run interleaved with FFmpeg")
    ap.add_argument("--skip", default="", help="NAME:ROW[,...]: build/row pairs not to time")
    ap.add_argument("--out", default="speed-out")
    ap.add_argument("--label", default=time.strftime("%Y%m%d-%H%M%S"))
    a = ap.parse_args()
    paths = {}
    for row in a.rows.split(","):
        if row not in ROWS:
            stop(f"unknown row '{row}' (known: {', '.join(ROWS)})")
    for clip in a.clips.split(","):
        if clip not in CLIPS:
            stop(f"unknown clip '{clip}' (known: {', '.join(CLIPS)})")
        opt, name = CLIPS[clip]
        base = getattr(a, opt)
        if not base:
            if opt == "clips_dir":
                stop(f"clip '{clip}' needs --clips-dir (or RETINA_SPEED_CLIPS): make the clips with scripts/speed_clips.sh CORPUS_DIR CLIPS_DIR")
            stop(f"clip '{clip}' needs --corpus (or RETINA_CORPUS): docs/FOOTAGE.md fetches the footage")
        paths[clip] = os.path.join(base, name)
        if not os.path.isfile(paths[clip]):
            stop(f"clip '{clip}': {paths[clip]} does not exist ({'scripts/speed_clips.sh makes it' if opt == 'clips_dir' else 'docs/FOOTAGE.md fetches it'})")
    arms_hw = [x for x in a.arms.split(",") if x]
    if not arms_hw or any(x not in ("none", "auto") for x in arms_hw):
        stop("--arms takes none and/or auto")
    tools, why = oracle.check("scripts/speed.py ...")
    if not tools:
        stop(why)
    print("\n".join(f"{n}: {t['path']}: {t['version']}" for n, t in tools.items()), file=sys.stderr)
    os.makedirs(a.out, exist_ok=True)
    work = os.path.join(a.out, "work")
    os.makedirs(work, exist_ok=True)
    builds = [tuple(x.split("=", 1)) for x in a.retina.split(",")]
    skip = set(a.skip.split(",")) if a.skip else set()
    n = str(a.threads)
    results = []
    for clip in a.clips.split(","):
        path = paths[clip]
        mid = round(duration(path) / 2, 3)
        for row in a.rows.split(","):
            args = arguments(row, **{"in": path, "out": work, "mid": mid})
            # (name, argv before the row's arguments, environment)
            arms = [("ffmpeg", [tools["ffmpeg"]["path"], "-threads", n, "-filter_threads", n], dict(os.environ))]
            for b, exe in builds:
                if f"{b}:{row}" in skip:
                    continue
                for hw in arms_hw:
                    env = dict(os.environ, RETINA_THREADS=n)
                    if hw == "none":
                        env["RETINA_HWDEC"] = "off"
                    arms.append((f"{b}-{hw}", [exe, "-hwaccel", "none"] if hw == "none" else [exe], env))
            times = {name: [] for name, _, _ in arms}
            rss = {name: [] for name, _, _ in arms}
            loads = []
            status, err = "OK", ""
            for _ in range(a.runs):
                for name, pre, env in arms:
                    if a.max_load > 0:
                        t0 = time.time()
                        while load1() >= a.max_load and time.time() - t0 < a.wait:
                            time.sleep(5)
                        if load1() >= a.max_load:
                            status = "PENDING-TIMING"
                            break
                    loads.append(load1())
                    secs, rc, e, mib = run(pre + ["-y"] + args, env)
                    if rc != 0:
                        status, err = f"{name} rc {rc}", e
                        break
                    times[name].append(secs)
                    rss[name].append(round(mib, 1))
                if status != "OK":
                    break
            med = {k: (statistics.median(v) if v else None) for k, v in times.items()}
            res = dict(oracle=tools["ffmpeg"], clip=clip, row=row, threads=a.threads, status=status, median=med, runs=times, err=err,
                       rss_mib={k: max(v, default=None) for k, v in rss.items()},
                       load_min=min(loads, default=None), load_max=max(loads, default=None),
                       load_median=statistics.median(loads) if loads else None)
            results.append(res)
            f = lambda x: f"{x:7.2f}" if x else "      -"
            cols = " ".join(f"{name} {f(med[name])}" for name, _, _ in arms)
            ratios = " ".join(f"{name}/ffmpeg {med[name] / med['ffmpeg']:.2f}" for name, _, _ in arms if name != "ffmpeg" and med[name] and med["ffmpeg"])
            print(f"{clip:5} {row:9} {status:6} {cols} | {ratios} | load {res['load_min']}-{res['load_max']} {err[:80]}", flush=True)
            with open(os.path.join(a.out, a.label + ".json"), "w") as f:
                json.dump(results, f, indent=1)
    failed = [r for r in results if r["status"] not in ("OK", "PENDING-TIMING")]
    pending = [r for r in results if r["status"] == "PENDING-TIMING"]
    for r in failed:
        print(f"FAILED {r['clip']} {r['row']}: {r['status']}: {r['err'].strip()[-300:]}", file=sys.stderr)
    if pending:
        print(f"PENDING-TIMING: {len(pending)} of {len(results)} rows have no complete timing (load over --max-load)", file=sys.stderr)
    return 1 if failed else 3 if pending else 0


if __name__ == "__main__":
    sys.exit(main())
