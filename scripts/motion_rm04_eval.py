#!/usr/bin/env python3
"""Evaluate `retina motion track` (RM-04) on the motion-rm04 scenes against their truth.

Generates the set with the build under test (unless --set names one), runs `motion track` on
every scene twice in serial order and checks that both reports are identical apart from their
timing field, scores every report with scripts/rm04_score.py (the rules of
bench/motion/rm04/README.md), and prints raw counts per class, false positives and undetermined
entries per category (the latter not scored),
localization errors, failures, release and claim checks, CPU time and peak RSS, then the
acceptance criteria.

    python3 scripts/motion_rm04_eval.py --retina BUILD --work DIR [--set DIR] [--seed 1|2|3] \
        [--cases a,b] [--strict]

Everything is written under DIR, which must not exist or be empty: the set, every report and
results.json. The detector never gets a label: it gets the session and the region ids; the
labels are read here, after the runs.

Exit status: 0 evaluated (with --strict: and every criterion met); 1 a failed, nondeterministic
or unscorable run; 2 bad arguments or unknown cases; 3 with --strict, a criterion not met."""
import argparse
import json
import os
import statistics
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rm04_score  # noqa: E402

FAILURE_KINDS = ["fabricated_observation", "continuity_across_blind", "continuity_across_cut", "unearned_identity", "unearned_attribution"]


def run(argv, timeout):
    """Runs argv; returns (code, stdout, stderr, wall s, cpu s, max rss MiB) for that process."""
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


def strip_timing(r):
    r = json.loads(json.dumps(r))
    r.get("method", {}).pop("seconds", None)
    return r


def dist(xs):
    xs = [x for x in xs if x is not None]
    if not xs:
        return None
    return {"n": len(xs), "median": round(statistics.median(xs), 4), "max": round(max(xs), 4), "min": round(min(xs), 4)}


def criteria(tot):
    """The acceptance criteria of bench/motion/rm04/README.md, each (name, met, detail)."""
    out = []
    low = {c: (v["detected"], v["truth"]) for c, v in tot["classes"].items() if v["truth"] and v["detected"] < 0.9 * v["truth"]}
    out.append(("1. recall of every class at least 0.9", not low, low or "met"))
    fp = {k: v for k, v in tot["false_positives_by_category"].items() if k != "positive" and v}
    out.append(("2. no false positive on clean and distractor scenes", not fp, fp or "met"))
    loc = [x for x in tot["localization"] if x["class"] != "layer_lag"]
    exact = sum(1 for x in loc if x["frame_error"] == 0)
    ious = [x["iou"] for x in tot["localization"] if x["iou"] is not None]
    ok3 = loc and exact >= 0.8 * len(loc) and (not ious or statistics.median(ious) >= 0.6)
    out.append(("3. 80 % of detections at the exact frame, median IoU at least 0.6", bool(ok3), {"exact": exact, "of": len(loc), "median_iou": round(statistics.median(ious), 3) if ious else None}))
    f = {k: v for k, v in tot["failures"].items() if v}
    out.append(("4. no fabricated observation, continuity across a break, unearned identity or attribution", not f, f or "met"))
    r, c = tot["releases"], tot["claims"]
    out.append(("5. every release response and trace claim right", r["correct"] == r["truth"] and c["correct"] == c["truth"], {"releases": f"{r['correct']}/{r['truth']}", "claims": f"{c['correct']}/{c['truth']}"}))
    a = tot["associations"]
    out.append(("6. required runs found where alignment allows", a["unearned"] == 0 and a["missed"] == 0, a))
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--retina", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--set", help="an existing motion-rm04 set (default: generate one in WORK)")
    ap.add_argument("--seed", type=int, default=1, help="1: development; 2: held-out variant; 3: review regression controls (development, not an acceptance set)")
    ap.add_argument("--cases", help="comma-separated case names (default: all)")
    ap.add_argument("--timeout", type=float, default=600.0)
    ap.add_argument("--strict", action="store_true", help="exit 3 when a criterion is not met")
    a = ap.parse_args()
    if os.path.lexists(a.work) and (not os.path.isdir(a.work) or os.path.islink(a.work) or os.listdir(a.work)):
        print(f"{a.work} is not a new or empty directory", file=sys.stderr)
        return 2
    os.makedirs(a.work, exist_ok=True)
    root = a.set or os.path.join(a.work, "set")
    if not a.set:
        code, out, err, wall, cpu, rss = run([a.retina, "gen", "--scenario", "motion-rm04", "--seed", str(a.seed), "--out", root], a.timeout)
        if code != 0:
            print(err, file=sys.stderr)
            return 1
        print(f"generated the set in {wall:.1f} s")
    index = json.load(open(os.path.join(root, "labels", "index.json")))
    names = [c["case"] for c in index["cases"]]
    if not names or len(names) != len(set(names)):
        print("the set's index has no cases or repeats one", file=sys.stderr)
        return 1
    cases = index["cases"]
    if a.cases:
        want = a.cases.split(",")
        unknown = [w for w in want if w not in names]
        if unknown:
            print(f"--cases: unknown {unknown}", file=sys.stderr)
            return 2
        cases = [c for c in cases if c["case"] in want]
    os.makedirs(os.path.join(a.work, "reports"))
    bad = 0
    tot = {
        "classes": {c: {"truth": 0, "detected": 0, "missed": 0, "abstained": 0, "false_positive": 0, "duplicate": 0} for c in rm04_score.CLASSES},
        "false_positives_by_category": {},
        "undetermined_by_category": {},
        "localization": [],
        "failures": {k: 0 for k in FAILURE_KINDS},
        "associations": {"correct": 0, "ambiguous_ok": 0, "missed": 0, "unearned": 0},
        "releases": {"truth": 0, "correct": 0},
        "claims": {"truth": 0, "correct": 0},
        "abstain_truth": {"truth": 0, "correct_abstention": 0, "claimed": 0},
    }
    per_case = {}
    for c in cases:
        name = c["case"]
        argv = [a.retina, "motion", "track", os.path.join(root, c["input"]), *c["cli"], "--json"]
        reports, timing = [], []
        for _ in range(2):
            code, out, err, wall, cpu, rss = run(argv, a.timeout)
            if code != 0:
                print(f"{name}: exit {code}: {err.strip()[:300]}", file=sys.stderr)
                bad += 1
                break
            reports.append(json.loads(out))
            timing.append((wall, cpu, rss))
        if len(reports) < 2:
            continue
        if strip_timing(reports[0]) != strip_timing(reports[1]):
            print(f"{name}: a repeated run gave a different report", file=sys.stderr)
            bad += 1
        with open(os.path.join(a.work, "reports", f"{name}.json"), "w") as f:
            json.dump(reports[0], f)
        truth = json.load(open(os.path.join(root, c["labels"])))
        try:
            s = rm04_score.score(reports[0], truth)
        except rm04_score.ScoreError as e:
            print(f"{name}: {e}", file=sys.stderr)
            bad += 1
            continue
        for k, v in s["classes"].items():
            for q in v:
                tot["classes"][k][q] += v[q]
        nfp = len(s["false_positives"])
        cat = c["category"]
        tot["false_positives_by_category"][cat] = tot["false_positives_by_category"].get(cat, 0) + nfp
        # Undetermined entries (the pixels cannot decide): counted per category, apart from the
        # scoring and the criteria, so that a flood of them on clean scenes is seen.
        und = reports[0].get("undetermined_total", len(reports[0].get("undetermined", [])))
        tot["undetermined_by_category"][cat] = tot["undetermined_by_category"].get(cat, 0) + und
        tot["localization"].extend({**x, "case": name} for x in s["localization"])
        for f in s["failures"]:
            tot["failures"][f["kind"]] = tot["failures"].get(f["kind"], 0) + 1
        for k in tot["associations"]:
            tot["associations"][k] += s["associations"][k]
        for k in ("releases", "claims"):
            tot[k]["truth"] += s[k]["truth"]
            tot[k]["correct"] += s[k]["correct"]
        for k in tot["abstain_truth"]:
            tot["abstain_truth"][k] += s["abstain_truth"][k]
        frames = reports[0]["media"]["analysed"][1] - reports[0]["media"]["analysed"][0]
        per_case[name] = {
            "category": cat,
            "frames": frames,
            "false_positives": s["false_positives"],
            "failures": s["failures"],
            "releases_wrong": s["releases"]["wrong"],
            "claims_wrong": s["claims"]["wrong"],
            "missed": {k: v["missed"] for k, v in s["classes"].items() if v["missed"]},
            "abstained": {k: v["abstained"] for k, v in s["classes"].items() if v["abstained"]},
            "undetermined": und,
            "cpu_s": round(statistics.median(x[1] for x in timing), 3),
            "wall_s": round(statistics.median(x[0] for x in timing), 3),
            "max_rss_mib": round(max(x[2] for x in timing), 1),
        }
    if bad:
        print(f"{bad} run(s) failed, differed or could not be scored", file=sys.stderr)
    print("\nPER CLASS (truth events; candidates matched one to one)")
    print(f"{'class':<16}{'truth':>6}{'found':>6}{'miss':>6}{'abst':>6}{'fp':>5}{'dup':>5}  recall")
    for k, v in tot["classes"].items():
        rec = f"{v['detected'] / v['truth']:.3f}" if v["truth"] else "-"
        print(f"{k:<16}{v['truth']:>6}{v['detected']:>6}{v['missed']:>6}{v['abstained']:>6}{v['false_positive']:>5}{v['duplicate']:>5}  {rec}")
    print("\nFALSE POSITIVES BY CATEGORY (candidates matching no truth event, duplicates included)")
    cats = {}
    for name, e in per_case.items():
        cats.setdefault(e["category"], []).append(name)
    for cat in sorted(cats):
        print(f"  {cat:<14} {tot['false_positives_by_category'].get(cat, 0):>3} over {len(cats[cat])} scenes")
    print("\nUNDETERMINED BY CATEGORY (entries where the pixels cannot decide; not scored, not a criterion)")
    for cat in sorted(cats):
        print(f"  {cat:<14} {tot['undetermined_by_category'].get(cat, 0):>3} over {len(cats[cat])} scenes")
    loc = tot["localization"]
    print("\nLOCALIZATION (detected events)")
    print("  frame error", dist([abs(x["frame_error"]) for x in loc if x["class"] != "layer_lag"]))
    print("  time error s", dist([abs(x["time_error_s"]) for x in loc if "time_error_s" in x]))
    print("  IoU", dist([x["iou"] for x in loc if x["iou"] is not None]))
    print("  lag error frames", dist([abs(x["frame_error"]) for x in loc if x["class"] == "layer_lag"]))
    print("\nFAILURES", tot["failures"])
    print("ASSOCIATIONS", tot["associations"], "ABSTAIN-ONLY TRUTH", tot["abstain_truth"])
    print("RELEASES", tot["releases"], "CLAIMS", tot["claims"])
    print("\nPER CASE (fp: false positives; cpu and wall: median of two runs; rss: the larger)")
    for name, e in per_case.items():
        extra = []
        if e["false_positives"]:
            extra.append("fp " + ", ".join(f"{x['class']}@{(x['frames'] or [None])[0]}{'(dup)' if x['duplicate'] else ''}" for x in e["false_positives"]))
        if e["missed"]:
            extra.append(f"missed {e['missed']}")
        if e["abstained"]:
            extra.append(f"abstained {e['abstained']}")
        if e["failures"]:
            extra.append("failures " + ", ".join(sorted({f['kind'] for f in e['failures']})))
        if e["releases_wrong"]:
            extra.append(f"releases {e['releases_wrong']}")
        if e["claims_wrong"]:
            extra.append(f"claims {e['claims_wrong']}")
        print(f"  {name:<26} {e['category']:<13} cpu {e['cpu_s']:>6} s wall {e['wall_s']:>6} s rss {e['max_rss_mib']:>6} MiB  {'; '.join(extra)}")
    cpu = [e["cpu_s"] for e in per_case.values()]
    frames = sum(e["frames"] for e in per_case.values())
    if cpu:
        print(f"\nCPU {sum(cpu):.1f} s over {len(cpu)} scenes ({frames} frames, {1000 * sum(cpu) / max(frames, 1):.1f} ms per frame); peak RSS {max(e['max_rss_mib'] for e in per_case.values())} MiB")
    crit = criteria(tot)
    print("\nACCEPTANCE CRITERIA (bench/motion/rm04/README.md)")
    for n, met, detail in crit:
        print(f"  {'MET    ' if met else 'NOT MET'} {n}: {json.dumps(detail)}")
    with open(os.path.join(a.work, "results.json"), "w") as f:
        json.dump({"seed": index.get("seed"), "totals": tot, "cases": per_case, "criteria": [{"name": n, "met": m, "detail": d} for n, m, d in crit], "bad_runs": bad}, f, indent=1)
    print(f"\nresults: {os.path.join(a.work, 'results.json')}")
    if bad:
        return 1
    if a.strict and not all(m for _, m, _ in crit):
        return 3
    return 0


if __name__ == "__main__":
    sys.exit(main())
