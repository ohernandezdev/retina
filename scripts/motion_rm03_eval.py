#!/usr/bin/env python3
"""Evaluate `retina motion regions` (RM-03) on the synthetic scenes against their exported truth.

Generates a motion-rm03 set with the build under test (unless --set names one), runs both
trackers on every scene in matched serial order (one untimed warm-up each, then block, flow,
flow, block per repetition), checks that repeated runs give identical reports, scores every
estimate with scripts/rm03_score.py (the tolerances of bench/motion/rm03/README.md, on
denominators fixed by the truth), and prints raw counts and error distributions per scene,
time and memory, and the default the README's rule picks.

    python3 scripts/motion_rm03_eval.py --retina BUILD --work DIR [--set DIR] [--reps 2] \
        [--seed 1|2|3|4] [--cases a,b] [--methods block,flow]

Everything is written under DIR (which must not exist or be empty): the set, every report and
results.json. The estimator never gets a label: it gets the session (or video), the region ids
with their roles and the scene's own options (such as --max-side); the labels are read here,
after the runs.

Exit status: 0 done; 1 a failed or nondeterministic run, a report that does not cover its truth
exactly, or nothing scored (no decision is printed then); 2 bad arguments or unknown cases."""
import argparse
import json
import os
import statistics
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rm03_score  # noqa: E402

def run(argv, timeout):
    """Runs argv; returns (code, stdout, wall s, cpu s, max rss MiB) for that process alone."""
    t0 = time.monotonic()
    p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    out, err = b"", b""
    # Read the pipes while waiting; wait4 gives this child's own usage.
    import threading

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
    p.returncode = os.waitstatus_to_exitcode(status)
    wall = time.monotonic() - t0
    return p.returncode, bufs.get("out", b"").decode("utf-8", "replace"), bufs.get("err", b"").decode("utf-8", "replace"), wall, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024.0


def strip_timing(r):
    r = json.loads(json.dumps(r))
    r.get("method", {}).pop("seconds", None)
    return r


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--retina", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--set", help="an existing motion-rm03 set (default: generate one in WORK)")
    ap.add_argument("--seed", type=int, default=1, help="1: development; 2: held-out variant; 3: the expanded set; 4: the regression controls")
    ap.add_argument("--reps", type=int, default=2)
    ap.add_argument("--cases", help="comma-separated case names (default: all)")
    ap.add_argument("--methods", default="block,flow")
    ap.add_argument("--timeout", type=float, default=600.0)
    a = ap.parse_args()
    if os.path.lexists(a.work) and (not os.path.isdir(a.work) or os.path.islink(a.work) or os.listdir(a.work)):
        print(f"{a.work} is not a new or empty directory", file=sys.stderr)
        return 2
    methods = a.methods.split(",")
    if len(methods) != len(set(methods)) or any(m not in ("block", "flow") for m in methods):
        print(f"--methods {a.methods}: block and/or flow", file=sys.stderr)
        return 2
    os.makedirs(a.work, exist_ok=True)
    root = a.set or os.path.join(a.work, "set")
    if not a.set:
        code, out, err, wall, cpu, rss = run([a.retina, "gen", "--scenario", "motion-rm03", "--seed", str(a.seed), "--out", root], a.timeout)
        if code != 0:
            print(err, file=sys.stderr)
            return 1
        print(f"generated the set in {wall:.1f} s")
    index = json.load(open(os.path.join(root, "labels", "index.json")))
    names = [c["case"] for c in index["cases"]]
    if len(names) != len(set(names)) or not names:
        print("the set's index has no cases or repeats one", file=sys.stderr)
        return 1
    if a.cases:
        want = a.cases.split(",")
        unknown = [w for w in want if w not in names]
        if unknown:
            print(f"--cases: unknown {unknown}", file=sys.stderr)
            return 2
        cases = [c for c in index["cases"] if c["case"] in want]
    else:
        cases = index["cases"]
    os.makedirs(os.path.join(a.work, "reports"))
    results = {"protocol": {"seed": index.get("seed"), "reps": a.reps, "order": "warm-up each, then (block, flow, flow, block) per repetition",
                            "env": {k: os.environ.get(k) for k in ["RETINA_THREADS", "RAYON_NUM_THREADS"]}}, "cases": {}}
    bad = 0
    totals = {m: {k: rm03_score.Tally(k) for k in rm03_score.KINDS} for m in methods}
    for c in cases:
        name = c["case"]
        argv = lambda m: [a.retina, "motion", "regions", os.path.join(root, c["input"]), *c["cli"], "--method", m, "--json"]
        runs = {m: [] for m in methods}
        reports = {}
        order = methods + [x for _ in range(a.reps) for x in (methods + methods[::-1])]
        for i, m in enumerate(order):
            code, out, err, wall, cpu, rss = run(argv(m), a.timeout)
            if code != 0:
                print(f"{name} {m}: exit {code}: {err.strip()[:300]}", file=sys.stderr)
                bad += 1
                break
            r = json.loads(out)
            if m not in reports:
                reports[m] = r
                with open(os.path.join(a.work, "reports", f"{name.replace('/', '_')}.{m}.json"), "w") as f:
                    json.dump(r, f)
            elif strip_timing(r) != strip_timing(reports[m]):
                print(f"{name} {m}: a repeated run gave a different report", file=sys.stderr)
                bad += 1
            if i >= len(methods):
                runs[m].append((wall, cpu, rss))
        truth = json.load(open(os.path.join(root, c["labels"])))
        entry = {"size": c["size"], "frames": c["frames"], "cli": c["cli"], "methods": {}}
        for m in methods:
            if m not in reports or not runs[m]:
                bad += 1
                continue
            try:
                t = rm03_score.score(reports[m], truth, rm03_score.max_side_of(c["cli"]))
            except rm03_score.ScoreError as e:
                print(f"{name} {m}: {e}", file=sys.stderr)
                bad += 1
                continue
            for k in rm03_score.KINDS:
                totals[m][k].merge(t[k])
            pairs = reports[m]["pairs_total"]
            timing = runs[m]
            entry["methods"][m] = {
                "pairs": pairs,
                **{k: t[k].json() for k in rm03_score.KINDS},
                "wall_s": round(statistics.median(x[0] for x in timing), 4),
                "cpu_s": round(statistics.median(x[1] for x in timing), 4),
                "cpu_ms_per_pair": round(1000 * statistics.median(x[1] for x in timing) / pairs, 3),
                "estimator_s": reports[m]["method"]["seconds"],
                "max_rss_mib": round(max(x[2] for x in timing), 1),
            }
        results["cases"][name] = entry
    if bad:
        print(f"{bad} run(s) failed or did not cover their truth: no decision", file=sys.stderr)
        with open(os.path.join(a.work, "results.json"), "w") as f:
            json.dump(results, f, indent=1)
        return 1

    def row(j):
        o = j["outcomes"]
        e = j["displacement"]["endpoint_error_px"] or {}
        d = j["displacement"]["direction_error_deg"] or {}
        sc = j["scale"]
        return (f"{o['correct']:>4} {o['inaccurate']:>4} {o['incomplete']:>4} {o['measured_when_abstain']:>4} {o['abstained']:>4} {o['correct_abstention']:>4} {o['either_abstained']:>4} "
                f"{e.get('median', '-'):>7} {e.get('max', '-'):>7} {d.get('max', '-'):>6} {str(j['displacement']['coverage']):>6} "
                f"{(sc['error'] or {}).get('max', '-'):>7} {sc['wrong']:>4} {sc['unknown']:>4} {str(sc['coverage']):>6} {j['false_motion']:>3}/{j['static_measured']:<3} {str(j['usable_coverage']):>6}")

    # ok correct, bad inaccurate, inc incomplete (an applicable quantity left unknown), mwa measured
    # where abstention was required, abs abstained where measurable, cab correct abstention, eab
    # either abstained; dcover/scover the displacement and scale (or scale ratio) coverage; swr and
    # sunk the scale (or ratio) values wrong and left unknown where applicable; cover usable coverage.
    head = "case                        meth   ok  bad  inc  mwa  abs  cab  eab epe_med epe_max dir_mx dcover scl_max  swr sunk scover  fm/st  cover"
    for part in rm03_score.KINDS:
        print(f"\n{part.upper()}\n{head}")
        for name, e in results["cases"].items():
            for m, x in e["methods"].items():
                print(f"{name:<27} {m:<5} {row(x[part])}")
        for m in methods:
            print(f"{'TOTAL':<27} {m:<5} {row(totals[m][part].json())}")
    print("\nTIME AND MEMORY (medians of the timed runs; RSS the largest)\ncase                        meth  pairs  wall_s  cpu_s  cpu_ms/pair  rss_MiB")
    for name, e in results["cases"].items():
        for m, x in e["methods"].items():
            print(f"{name:<27} {m:<5} {x['pairs']:>5} {x['wall_s']:>7} {x['cpu_s']:>6} {x['cpu_ms_per_pair']:>11} {x['max_rss_mib']:>8}")
    print("\nVISIBILITY AND CONFIDENCE (regions)")
    for m in methods:
        j = totals[m]["regions"].json()
        print(f"{m:<5} visibility {j['visibility']} confidence {j['confidence']}")

    summary = {}
    for m in methods:
        t = totals[m]
        d = rm03_score.decision_inputs(t)
        if d["scored"] == 0:
            print("nothing scored: no decision", file=sys.stderr)
            return 1
        cpu = [x["cpu_ms_per_pair"] for e in results["cases"].values() for mm, x in e["methods"].items() if mm == m]
        rss = [x["max_rss_mib"] for e in results["cases"].values() for mm, x in e["methods"].items() if mm == m]
        # Failures over every scored row and usable coverage over every measurable row, all four
        # kinds together (bench/motion/rm03/README.md, "Scoring").
        summary[m] = {**d, "median_cpu_ms_per_pair": statistics.median(cpu), "max_rss_mib": max(rss)}
    print("\nCOVERAGE BY KIND AND QUANTITY (correct over measurable rows where applicable)")
    for m in methods:
        parts = []
        for k in rm03_score.KINDS:
            j = totals[m][k].json()
            qs = " ".join(f"{n} {v['coverage']} ({v['wrong']} wrong, {v['unknown']} unknown)" for n, v in j["quantities"].items())
            parts.append(f"{k}: rows {j['correct_measurable']}/{j['measurable']} = {j['usable_coverage']}; {qs}")
        print(f"{m:<5} " + "\n      ".join(parts))
    print("\nDECISION INPUT", json.dumps(summary))
    if len(methods) == 2:
        try:
            pick, why = rm03_score.rule(summary, methods[0], methods[1])
        except rm03_score.ScoreError as e:
            print(f"no decision: {e}", file=sys.stderr)
            return 1
        print(f"DEFAULT BY THE RULE: {pick} ({why})")
        results["decision"] = {"pick": pick, "why": why, "inputs": summary}
    results["totals"] = {m: {k: totals[m][k].json() for k in rm03_score.KINDS} for m in methods}
    with open(os.path.join(a.work, "results.json"), "w") as f:
        json.dump(results, f, indent=1)
    print(f"\nresults: {os.path.join(a.work, 'results.json')}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
