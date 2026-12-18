#!/usr/bin/env python3
"""Measure `retina motion index` and `retina motion query` (RM-05) on the motion-rm05 scenes.

Generates the set with the build under test, indexes every scene (and indexes it again, which
must reuse the index), runs a fixed list of queries twice each as new processes, counts the
images and bytes each query left on disk, and prints per run: wall time, CPU time and peak RSS of
that process, the index size, the frames decoded, the coverage of each moment with its
denominators, and what was omitted. A full-decode reference (`motion cadence`, one decode of every
frame) is measured on the portfolio scene for scale.

    python3 scripts/motion_rm05_eval.py --retina BUILD --work DIR [--timeout 600]

Everything is written under DIR, which must not exist or be empty: the set, every report and
results.json. No label is given to any command; nothing here is tuned.

Exit status: 0 measured; 1 a failed run or a budget exceeded on disk; 2 bad arguments."""
import argparse
import json
import os
import subprocess
import sys
import threading
import time

SCENES = ["portfolio-run-02", "long-run-720p", "repeat-overlap", "quiet-gaps", "anchors-contradictory", "anchors-one", "bare-vfr-reorder/clip.mp4"]

# (name, input, arguments): the input is a path under the set, or None for a request file.
QUERIES = [
    ("roadmap-request", None, ["--request", "{set}/request.json"]),
    ("late-window-time", "portfolio-run-02", ["--window", "18.0..18.5", "--max-images", "4"]),
    ("long-late-action", "long-run-720p", ["--action", "reverse-scroll-1", "--region", "title", "--max-images", "3", "--max-bytes", "750000"]),
    ("long-late-window", "long-run-720p", ["--window", "57.0..58.0", "--max-images", "4", "--max-bytes", "2000000"]),
    ("late-window-frames", "portfolio-run-02", ["--frames", "560..580", "--region", "title", "--max-images", "6", "--max-bytes", "400000"]),
    ("run-number-1", "repeat-overlap", ["--animation", "card.open", "--instance", "1", "--max-images", "4"]),
    ("run-string-1", "repeat-overlap", ["--animation", "card.open", "--instance", '"1"', "--max-images", "4"]),
    ("overlapping-runs", "repeat-overlap", ["--animation", "toast.show", "--max-images", "6"]),
    ("whole-quiet-gaps", "quiet-gaps", ["--max-images", "4"]),
    ("quiet-window", "quiet-gaps", ["--window", "1.5..3.0", "--max-images", "3"]),
    ("bare-reordered", "bare-vfr-reorder/clip.mp4", ["--frames", "0..12", "--max-images", "6"]),
    ("unplaced-action", "anchors-one", ["--action", "tap-1"]),
]


def run(argv, timeout):
    """Runs argv; returns (code, stdout, stderr, wall s, cpu s, max rss MiB) of that process."""
    t0 = time.monotonic()
    p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    bufs = {}

    def reader(name, f):
        bufs[name] = f.read()

    ts = [threading.Thread(target=reader, args=(n, f)) for n, f in (("out", p.stdout), ("err", p.stderr))]
    for t in ts:
        t.start()
    timer = threading.Timer(timeout, p.kill)
    timer.start()
    _, status, ru = os.wait4(p.pid, 0)
    timer.cancel()
    for t in ts:
        t.join()
    code = os.waitstatus_to_exitcode(status)
    return code, bufs.get("out", b"").decode("utf-8", "replace"), bufs.get("err", b"").decode("utf-8", "replace"), time.monotonic() - t0, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024.0


def on_disk(out):
    """(image files, their bytes) in OUT/images, counted here, apart from any report."""
    d = os.path.join(out, "images")
    if not os.path.isdir(d):
        return 0, 0
    files = [os.path.join(d, f) for f in os.listdir(d)]
    return len(files), sum(os.path.getsize(f) for f in files if os.path.isfile(f))


def summarize(r, disk):
    """One row of a query report: budget against disk, decoding, and coverage with denominators."""
    b = r.get("budget", {})
    moments = []
    for m in r.get("moments", []):
        c = m.get("coverage", {})
        moments.append({
            "kind": m.get("kind"),
            "key": m.get("key"),
            "status": m.get("status"),
            "frames_shown": f"{c.get('frames_shown', 0)}/{c.get('frames', 0)}",
            "alerts_shown": f"{c.get('alerts', {}).get('shown', 0)}/{c.get('alerts', {}).get('total', 0)}",
            "transitions_shown": f"{c.get('transitions', {}).get('shown', 0)}/{c.get('transitions', {}).get('total', 0)}",
            "unalerted_shown": f"{c.get('transitions', {}).get('without_alerts_shown', 0)}/{c.get('transitions', {}).get('without_alerts', 0)}",
        })
    cost = r.get("cost", {})
    return {
        "index": r.get("index", {}).get("status"),
        "images": disk[0],
        "image_bytes": disk[1],
        "max_images": b.get("max_images"),
        "max_bytes": b.get("max_bytes"),
        "within_budget": disk[0] <= (b.get("max_images") or 0) and disk[1] <= (b.get("max_bytes") or 0),
        "report_matches_disk": (b.get("images"), b.get("bytes")) == disk,
        "decoded_samples": cost.get("decoded_samples"),
        "frames_total": cost.get("frames_total"),
        "detector_s": cost.get("detector_s"),
        "stages_s": cost.get("stages_s"),
        "omitted": r.get("omitted_total"),
        "omitted_by_reason": r.get("omitted_by_reason"),
        "next_window": r.get("next_window", {}).get("frames"),
        "metadata_bytes": r.get("metadata", {}).get("bytes"),
        "tokens_measured": r.get("tokens", {}).get("measured"),
        "moments": moments,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--retina", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--timeout", type=float, default=600.0)
    a = ap.parse_args()
    if os.path.exists(a.work) and (not os.path.isdir(a.work) or os.listdir(a.work)):
        print(f"--work {a.work}: give a new or empty directory", file=sys.stderr)
        return 2
    os.makedirs(a.work, exist_ok=True)
    root = os.path.join(a.work, "set")
    code, out, err, wall, cpu, rss = run([a.retina, "gen", "--scenario", "motion-rm05", "--seed", "1", "--out", root], a.timeout)
    if code != 0:
        print(f"gen failed: {err}", file=sys.stderr)
        return 1
    res = {"index": {}, "queries": {}, "reference": {}}
    bad = []
    for sc in SCENES:
        rows = []
        for attempt in ("build", "reuse"):
            code, out, err, wall, cpu, rss = run([a.retina, "motion", "index", os.path.join(root, sc), "--json"], a.timeout)
            if code != 0:
                bad.append(f"index {sc} {attempt}: exit {code}: {err.strip()[:200]}")
                break
            r = json.loads(out)
            ip = os.path.join(root, sc + ".retina-motion-index") if sc.endswith(".mp4") else os.path.join(root, sc, ".retina-motion-index")
            rows.append({"attempt": attempt, "status": r["index"]["status"], "wall_s": round(wall, 3), "cpu_s": round(cpu, 3), "max_rss_mib": round(rss, 1),
                         "index_bytes": os.path.getsize(ip), "decoded_frames": r["cost"].get("decoded_frames_total", r["cost"].get("decoded_frames")),
                         "frames": r["cost"].get("frames"), "stages_s": r["cost"].get("stages_s")})
        res["index"][sc] = rows
    for name, inp, args in QUERIES:
        rows = []
        for attempt in (1, 2):
            out_dir = os.path.join(a.work, "evidence", f"{name}-{attempt}")
            argv = [a.retina, "motion", "query"] + ([os.path.join(root, inp)] if inp else []) + [x.replace("{set}", root) for x in args] + ["--out", out_dir, "--json"]
            code, out, err, wall, cpu, rss = run(argv, a.timeout)
            if code != 0:
                bad.append(f"query {name}: exit {code}: {out.strip()[:300]}")
                break
            r = json.loads(out)
            with open(os.path.join(a.work, "evidence", f"{name}-{attempt}.json"), "w") as f:
                json.dump(r, f, indent=1)
            row = summarize(r, on_disk(out_dir))
            row.update({"attempt": attempt, "wall_s": round(wall, 3), "cpu_s": round(cpu, 3), "max_rss_mib": round(rss, 1)})
            if not row["within_budget"] or not row["report_matches_disk"]:
                bad.append(f"query {name}: budget or disk mismatch: {row}")
            rows.append(row)
        res["queries"][name] = rows
    code, out, err, wall, cpu, rss = run([a.retina, "motion", "cadence", os.path.join(root, "portfolio-run-02"), "--json"], a.timeout)
    ref_long = run([a.retina, "motion", "cadence", os.path.join(root, "long-run-720p"), "--json"], a.timeout)
    res["reference_long"] = {"what": "motion cadence: one CPU decode of all 1800 frames of long-run-720p (exact copies)", "exit": ref_long[0], "wall_s": round(ref_long[3], 3), "cpu_s": round(ref_long[4], 3), "max_rss_mib": round(ref_long[5], 1)}
    res["reference"] = {"what": "motion cadence: one CPU decode of all 600 frames (exact copies)", "exit": code, "wall_s": round(wall, 3), "cpu_s": round(cpu, 3), "max_rss_mib": round(rss, 1)}
    res["failures"] = bad
    with open(os.path.join(a.work, "results.json"), "w") as f:
        json.dump(res, f, indent=1)
    print("| scene | attempt | status | wall s | CPU s | peak RSS MiB | index bytes | decoded frames |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for sc, rows in res["index"].items():
        for x in rows:
            print(f"| {sc} | {x['attempt']} | {x['status']} | {x['wall_s']} | {x['cpu_s']} | {x['max_rss_mib']} | {x['index_bytes']} | {x['decoded_frames']} of {x['frames'] or '-'} |")
    print()
    print("| query | run | wall s | CPU s | peak RSS MiB | decoded samples | images | image bytes | frames shown | alerts shown | transitions shown | unalerted shown | omitted | next window |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for name, rows in res["queries"].items():
        for x in rows:
            m = x["moments"]
            col = lambda k: ", ".join(y[k] for y in m) or "-"
            print(f"| {name} | {x['attempt']} | {x['wall_s']} | {x['cpu_s']} | {x['max_rss_mib']} | {x['decoded_samples']} of {x['frames_total']} | {x['images']}/{x['max_images']} | "
                  f"{x['image_bytes']}/{x['max_bytes']} | {col('frames_shown')} | {col('alerts_shown')} | {col('transitions_shown')} | {col('unalerted_shown')} | {x['omitted']} | {x['next_window']} |")
    ref = res["reference"]
    print(f"\nreference (full decode, motion cadence on portfolio-run-02): wall {ref['wall_s']} s, CPU {ref['cpu_s']} s, peak RSS {ref['max_rss_mib']} MiB")
    rl = res["reference_long"]
    print(f"reference (full decode, motion cadence on long-run-720p): wall {rl['wall_s']} s, CPU {rl['cpu_s']} s, peak RSS {rl['max_rss_mib']} MiB")
    for b in bad:
        print(f"FAILED: {b}", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
