#!/usr/bin/env python3
"""Freeze or check the Retina Motion RM-01 baseline (bench/motion/rm01/).

Generates the synthetic motion/0.1 set with the build under test, hashes every file, runs a
pinned Retina release (0.8.2) on each video with the commands below, summarises what the build's
`retina motion validate` reports, and writes or checks bench/motion/rm01/baseline-v0.8.2.json.
The labels (bench input, generated beside the sessions) are copied into the baseline; the
validator never reads them.

    python3 scripts/motion_baseline.py --retina BUILD --pinned RETINA_0_8_2 --work DIR \
        (--write | --check) [--baseline bench/motion/rm01/baseline-v0.8.2.json]

Every command runs under scripts/guard.py's memory and time limits. DIR must not exist or be
empty; nothing outside it is written except the baseline with --write.

Exit status: 0 written or matching, 1 a difference or a failed command, 2 bad arguments."""
import argparse
import hashlib
import json
import os
import sys

import guard

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BASELINE = os.path.join(ROOT, "bench", "motion", "rm01", "baseline-v0.8.2.json")
# SHA-256 of the official retina-x86_64-unknown-linux-gnu 0.8.2 binary: a development build also
# says `retina 0.8.2`, so the version alone cannot tell them apart.
PINNED_SHA256 = "bdd0b3f8a25451f1bfb620a7ebc3de22f7b5a6b73b8044e08b7d6a69cd0f52bf"
VIDEOS = ["bare", "clean-a", "clean-b", "interrupt", "repeat-overlap", "vfr-offset", "no-anchors"]
PROBE = ["probe", "-v", "error", "-select_streams", "v:0", "-show_entries",
         "stream=codec_name,time_base,start_time,duration,nb_frames,r_frame_rate,avg_frame_rate:packet=pts,duration", "-of", "json"]
QA = ["qa", "--json", "--brief", "--no-audio"]
INFO = ["info", "--json"]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def run(argv, cwd):
    r = guard.run(argv, cwd=cwd, timeout=120, memory=4 << 30)
    if r.limit:
        raise SystemExit(f"stopped at the {r.limit}: {' '.join(argv)}")
    return r.returncode, r.stdout.decode("utf-8", "replace")


def tree(root):
    out = {}
    for d, dirs, files in os.walk(root):
        dirs.sort()
        for f in sorted(files):
            p = os.path.join(d, f)
            rel = os.path.relpath(p, root).replace(os.sep, "/")
            out[rel] = "symlink" if os.path.islink(p) else sha256(p)
    return out


def summary(report):
    """What the validator established, without paths."""
    m = report.get("media") or {}
    a = report.get("animations") or {}
    t = report.get("trace") or {}
    return {
        "valid": report.get("valid"),
        "mode": report.get("mode"),
        "clock": {k: report["clock"].get(k) for k in ("kind", "kind_source", "step_num", "step_den")},
        "media": {k: m.get(k) for k in ("kind", "frames", "time_base", "first_pts", "first_pts_s", "last_pts_s", "missing_numbers")} | {"constant": (m.get("intervals") or {}).get("constant")},
        "trace": {"rows": t.get("rows"), "complete": t.get("complete"), "unmarked_gaps": t.get("unmarked_gaps"),
                  "marked_gaps": [g["frames"] for g in t.get("marked_gaps") or []]} if t else None,
        "runs": [{k: r.get(k) for k in ("id", "run", "status")} | {"start_f": (r.get("start") or {}).get("f"), "end_f": (r.get("end") or {}).get("f")} for r in a.get("runs") or []],
        "coverage": a.get("coverage"),
        "never_triggered": a.get("never_triggered"),
        "errors": sorted({e["code"] for e in report.get("errors") or []}),
        "warnings": sorted({w["code"] for w in report.get("warnings") or []}),
    }


def build(args):
    work = os.path.abspath(args.work)
    if os.path.exists(work) and os.listdir(work):
        raise SystemExit(f"{work} is not empty")
    os.makedirs(work, exist_ok=True)
    s = os.path.join(work, "set")
    code, out = run([args.retina, "gen", "--scenario", "motion-rm01", "--seed", "1", "--out", s], work)
    if code:
        raise SystemExit(f"gen failed ({code}): {out}")
    with open(os.path.join(s, "labels", "labels.json"), encoding="utf-8") as f:
        labels = json.load(f)
    code, version = run([args.pinned, "--version"], work)
    pinned = {"version": version.strip(), "sha256": sha256(args.pinned)}
    if not pinned["version"].startswith("retina 0.8.2"):
        raise SystemExit(f"the pinned binary is {pinned['version']!r}, not retina 0.8.2")
    if pinned["sha256"] != PINNED_SHA256:
        raise SystemExit(f"the pinned binary's SHA-256 is {pinned['sha256']}, not the official 0.8.2 Linux binary's {PINNED_SHA256}")
    cases = {}
    for c in labels["cases"]:
        name = c["case"]
        if c.get("platform") == "unix" and os.name != "posix":
            continue
        code, out = run([args.retina, "motion", "validate", c["input"], "--json"], s)
        entry = {"labels": c, "motion_validate": {"exit": code, **summary(json.loads(out))}}
        if name in VIDEOS:
            clip = "bare/clip.mp4" if name == "bare" else f"{name}/clip.mp4"
            obs = {}
            for key, argv in (("probe", PROBE), ("qa", QA), ("info", INFO)):
                code, out = run([args.pinned, *argv[:1], clip, *argv[1:]] if key != "probe" else [args.pinned, *argv, clip], s)
                v = json.loads(out) if out.strip() else None
                if isinstance(v, dict):
                    v.pop("path", None)
                obs[key] = {"exit": code, "output": v}
            entry["v0.8.2"] = obs
        cases[name] = entry
    return {
        "schema": "retina-motion-baseline/0.1",
        "milestone": "RM-01",
        "pinned": pinned,
        "generator": {"command": "retina gen --scenario motion-rm01 --seed 1 --out set", "files": tree(s)},
        "commands": {
            "probe": "retina " + " ".join(PROBE) + " <clip>",
            "qa": "retina qa <clip> --json --brief --no-audio",
            "info": "retina info <clip> --json (path removed)",
            "motion_validate": "retina motion validate <input> --json (build under test, summarised)",
        },
        "cases": cases,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--retina", required=True, help="the build under test (has `motion validate`)")
    ap.add_argument("--pinned", required=True, help="the official retina 0.8.2 binary")
    ap.add_argument("--work", required=True, help="an empty or new directory for the set")
    ap.add_argument("--baseline", default=BASELINE)
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--write", action="store_true")
    g.add_argument("--check", action="store_true")
    args = ap.parse_args()
    for p in (args.retina, args.pinned):
        if not os.path.isfile(p):
            ap.error(f"{p} is not a file")
    args.retina, args.pinned = os.path.abspath(args.retina), os.path.abspath(args.pinned)
    got = build(args)
    if args.write:
        os.makedirs(os.path.dirname(args.baseline), exist_ok=True)
        with open(args.baseline, "w", encoding="utf-8") as f:
            json.dump(got, f, indent=1, sort_keys=True)
            f.write("\n")
        print(f"wrote {args.baseline}")
        return 0
    with open(args.baseline, encoding="utf-8") as f:
        want = json.load(f)
    got = json.loads(json.dumps(got, sort_keys=True))
    diffs = []

    def walk(a, b, at):
        if type(a) is not type(b):
            diffs.append(f"{at}: {a!r} != {b!r}")
        elif isinstance(a, dict):
            for k in sorted(set(a) | set(b)):
                if k not in a or k not in b:
                    diffs.append(f"{at}.{k}: only in {'baseline' if k in a else 'this run'}")
                else:
                    walk(a[k], b[k], f"{at}.{k}")
        elif isinstance(a, list):
            if len(a) != len(b):
                diffs.append(f"{at}: {len(a)} items != {len(b)}")
            for i, (x, y) in enumerate(zip(a, b)):
                walk(x, y, f"{at}[{i}]")
        elif a != b:
            diffs.append(f"{at}: {a!r} != {b!r}")

    walk(want, got, "baseline")
    for d in diffs[:50]:
        print(d)
    print("baseline matches" if not diffs else f"{len(diffs)} differences")
    return 1 if diffs else 0


if __name__ == "__main__":
    sys.exit(main())
